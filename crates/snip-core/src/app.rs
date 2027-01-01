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
//! `copy_image_then` (the clipboard's thread answers with `Event::Copied`), saving on the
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
use snip_win::screenclip::{self, AlwaysStatus, ClipKind, ClipRequest};
use snip_win::{
    FullScreenCheck, HookEvent, HotKeys, Journal, KeyRouting, KeyboardHook, OverlayKey,
    PRINT_SCREEN, RegistryStore, STARTUP, SaveFailure, Store, SystemSetting, TestRegistryStore,
    Tray, TrayCommand, Trigger, Watchdog, WinError,
};
use snip_win::{legacy, notification};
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
use crate::prefix_warm::{self, PrefixWarm};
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
pub const NO_SYSTEM_CHANGES_VAR: &str = "SNIP_NO_SYSTEM_CHANGES";
/// When set to a name, this copy is a test copy: Windows settings are read and changed
/// under `HKCU\Software\snip-test\<name>` ([`TestRegistryStore`]) instead of where Windows
/// keeps them, and Core runs headless ([`Options::headless`]: no key, no window, no tray,
/// no windows helper). For tests that start real `facet.exe` processes. Honoured only by
/// debug builds, and only with [`DATA_DIR_VAR`] naming a folder of its own (not the user's
/// `%LOCALAPPDATA%\Facet` or `%APPDATA%\Facet`, nor the `...\snip` ones of the copy named
/// snip), so the test store never meets the
/// user's journal.
pub const TEST_REGISTRY_VAR: &str = "SNIP_TEST_REGISTRY";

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

/// The user's own folders under `base` (`%APPDATA%` or `%LOCALAPPDATA%`): Facet's, and the
/// one of the copy named snip, which Facet moves on start.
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

/// Takes over the journal entries the copy named snip recorded ([`legacy::reconcile`]),
/// and once that has happened, clears snip's notifications from the notification centre
/// (only with the real desktop: a test copy's store is not where Windows looks). Nothing to
/// do (the usual start) costs one look through the journal in memory.
fn take_over_snips_journal(journal: &mut Journal, store: &mut dyn Store, desktop: bool) {
    match legacy::reconcile(journal, store) {
        Ok(ids) if ids.is_empty() => {}
        Ok(ids) => {
            info!(
                ?ids,
                "journal: snip's entries put back, Facet's names follow"
            );
            if desktop {
                notification::clear_legacy_history();
            }
        }
        Err(e) => error!("journal: snip's entries not all put back: {e}"),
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
pub fn no_full_screen() -> FullScreenCheck {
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
pub const CALL_WAIT: Duration = Duration::from_secs(4);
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

    /// The journal entries the copy named snip left are taken over ([`take_over_snips_journal`]).
    fn take_over_snips(&mut self) {
        if self.apply
            && let Some(journal) = self.journal.as_mut()
        {
            take_over_snips_journal(journal, self.store.as_mut(), self.notify_shell);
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
    /// picture again (C3, [`App::pin_png_made`]).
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
    let result = place(std::slice::from_ref(file.path_buf()), ticket);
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
    /// The clipboard's PNG of the picture, once made, for its kept capture (C3): only while
    /// Windows notifications may keep it.
    clip_png: Option<snip_output::ClipPng>,
}

/// What becomes of a delivered capture's file (read with "clipboard first"). The overlay delivers a capture on release with Quick markup off, and on Copy or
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

/// "Mark up" (or a click on the card,) on the card of `last`. This is the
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

/// Quick markup's drawing `doc` painted into `region` of `frozen` on the graphics card,
/// straight from the frozen monitors' textures, starting an asynchronous read-back so the UI
/// thread never stalls the overlay's exit fade waiting for the GPU copy.
fn start_flatten_frozen(
    r: &Renderer,
    frozen: &Frozen,
    doc: &Document,
    region: &Region,
) -> Result<Flattening, WinError> {
    let bounds = region_bounds(region);
    let mut images = Vec::new();
    for m in frozen.layout().monitors() {
        if let (Some(_), Some(texture)) = (m.bounds.intersect(&bounds), frozen.texture(m.id)) {
            let at = Point {
                x: m.bounds.left,
                y: m.bounds.top,
            };
            images.push((r.texture_image(texture)?, at));
        }
    }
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
        .unwrap_or_else(|| Bitmap::new(region_bounds(region).size()));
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

/// Whether Core quits (`snip quit`) once each modified editor was asked and `unsaved` of
/// them are still modified (the user cancelled one).
fn may_quit(unsaved: usize) -> bool {
    unsaved == 0
}

/// The bounds of `region`, physical pixels on the virtual desktop.
fn region_bounds(region: &Region) -> Rect {
    match region {
        Region::Rect(r) => *r,
        Region::Path(p) => p.bounds(),
    }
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

/// Whether holding the screenshot prefix (`Win+Shift`) may open Desktop Duplication ahead
/// of `S`: only when no full-screen app or game is in front, so holding `Win+Shift` in a
/// game never disturbs Independent Flip or causes a frame hitch.
fn should_warm_duplication(full_screen_app: bool) -> bool {
    !full_screen_app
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

/// Env switch (`SNIP_FS_PREFIX_WARM=1`, builds with test hooks only) for screen A/B testing
/// of off-screen marks warm-up (`Overlay::prefix_warm`) on `Win+Shift` over a full-screen
/// app. Off by default so holding `Win+Shift` over a game submits zero GPU work.
fn full_screen_prefix_warm_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| snip_win::test_var_os!("SNIP_FS_PREFIX_WARM").is_some_and(|v| v == "1"))
}

/// Whether `on_prefix(true)` may run off-screen marks warm-up (`Overlay::prefix_warm`):
/// always on the desktop when `ready`, and over a full-screen app only when the
/// `SNIP_FS_PREFIX_WARM=1` A/B switch is set.
fn should_prefix_warm(ready: bool, full_screen_app: bool, fs_prefix_warm: bool) -> bool {
    ready && (!full_screen_app || fs_prefix_warm)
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
fn ms_since(t: Instant) -> f64 {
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
        // Step 3 of the start-up order (main.rs): the entries the copy named snip recorded
        // under its names are put back to their originals and dropped, BEFORE
        // `apply_system` below writes anything; it then writes Facet's names, recording the
        // values there now, which are Windows' originals.
        let mut system = System {
            journal,
            store,
            apply: system_changes,
            notify_shell: windows,
            exited: false,
        };
        if !settings_unreadable {
            system.take_over_snips();
        }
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
    /// ([`Settings::recording_offered`]), unless it stops the recording under way.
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
            Trigger::Record if self.paused || !self.settings.recording_offered() => {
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
        let allowed = ready && should_warm_duplication(full_screen_app);
        let paint = should_prefix_warm(ready, full_screen_app, full_screen_prefix_warm_enabled())
            && self.prefix_warm.on_prefix(Instant::now());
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
        if made {
            // SAFETY: our own window, on this thread. Don't keep a boost without an expiry.
            if unsafe {
                SetTimer(
                    Some(self.hwnd),
                    WARM_TIMER,
                    warm::LIFE.as_millis() as u32,
                    None,
                )
            } == 0
            {
                self.drop_warm(DropReason::Unused);
            }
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
        let done = overlay.warm_up();
        info!(
            why,
            queries_ms = check_ms + done.queries_ms,
            duplication_ms,
            sessions,
            hdr_converter,
            hdr_ms,
            total_ms = ms_since(started),
            "warm-up: overlay"
        );
    }

    /// The display changed: [`LAYOUT_TIMER`] is set (again), so the overlay is made for
    /// the new monitors and warmed once the changes stop.
    fn schedule_layout_warm(&self) {
        if self.overlay.is_none() {
            return;
        }
        // SAFETY: our own window, on this thread; no callback, so WM_TIMER is posted to it.
        // Setting it again restarts it. If it fails, the next capture makes the windows
        // itself, cold, as before.
        unsafe {
            SetTimer(
                Some(self.hwnd),
                LAYOUT_TIMER,
                LAYOUT_SETTLE.as_millis() as u32,
                None,
            )
        };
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
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), LAYOUT_TIMER) };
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
            None if self.warm.deadline().is_none() => self.stop_warm_timer(),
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
        self.stop_warm_timer();
        self.release_prefix();
        info!(
            ?reason,
            kept_ms = snip_capture::ms(kept),
            "warm-up: prefix released"
        );
    }

    fn stop_warm_timer(&self) {
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), WARM_TIMER) };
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
    pub fn retry_failed_keys(&mut self) {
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

    /// Whether the next capture's Quick markup toolbar has "Scan text", from the settings in
    /// use (`[text] enabled`); for tests.
    pub fn markup_shows_scan_text(&self) -> bool {
        crate::markup::toolbar_has_scan_text(self.settings.text.enabled)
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
                    self.show_toast(
                        self.toast_area(),
                        ToastSays::Say(snip_render::ToastKind::Problem, why),
                    );
                }
            }
            // Its own launch does the work, after ending Core; one handed over is dropped.
            Command::UninstallCleanup => info!("uninstall-cleanup: not done by Core"),
        }
    }

    /// Tells the user that Core's pipe still cannot listen ([`crate::ipc_server::NO_PIPE`]).
    pub(crate) fn tell_no_pipe(&mut self) {
        let area = self.toast_area();
        self.show_toast(
            area,
            ToastSays::Say(snip_render::ToastKind::Problem, crate::ipc_server::NO_PIPE),
        );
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
            ClipKind::Recording if !self.settings.recording_offered() => {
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
            // A toast holds: the loop's timed wait ends at the hold's end (it once stayed
            // until the next capture); a message may wake it before.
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
        let mut push_unique = |h: HANDLE| {
            if !waits.contains(&h) {
                waits.push(h);
            }
        };
        if let Some(handles) = self.preview.as_ref().and_then(Preview::frame_waits) {
            active = true;
            for h in handles {
                push_unique(h);
            }
        }
        if let Some(handles) = self.toast.as_ref().and_then(Toast::frame_waits) {
            active = true;
            for h in handles {
                push_unique(h);
            }
        }
        if let Some(handles) = self
            .tray_menu
            .as_ref()
            .and_then(TrayMenuWindow::frame_waits)
        {
            active = true;
            for h in handles {
                push_unique(h);
            }
        }
        if let Some(handles) = self.pin_menu.as_ref().and_then(|m| m.1.frame_waits()) {
            active = true;
            for h in handles {
                push_unique(h);
            }
        }
        for h in self.editors.iter().filter_map(Editor::frame_waits) {
            active = true;
            push_unique(h);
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
                self.settings_toast(SETTINGS_NOT_SAVED);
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
    /// window call ([`Toast::stage`]), so it never holds up the clipboard's thread, whose
    /// calls wait for the same window manager's lock as window calls (staging with them cost
    /// the copy 0.4 ms on the screen, 2026-12-11). The clipboard's answer then names, places
    /// and shows the window in one go. Only when no toast shows (one that
    /// does may take the new one's place: [`Toast::show`]). On the screen it shows the toast
    /// ~0.9 ms sooner with the clipboard unchanged (2026-12-11). A staged toast no longer
    /// wanted (another capture, a failed copy, a different text) goes back to its slot, hidden.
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
            // SAFETY: our own window and timer. The drain after dispatch advances the round.
            let _ = unsafe { KillTimer(Some(self.hwnd), SAVE_QUESTION_TIMER) };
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
        let draining = crate::turn_watch::drain_begins();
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
            // SAFETY: our own window, on this thread; no callback, so WM_TIMER is posted to
            // it. If it fails, the memory is only kept until the next idle turn's timer.
            idle_trim::Timer::Set => unsafe {
                self.idle_trim.timer_set(SetTimer(
                    Some(self.hwnd),
                    IDLE_TRIM_TIMER,
                    idle_trim::DELAY.as_millis() as u32,
                    None,
                ));
            },
            // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
            idle_trim::Timer::Kill => unsafe {
                let _ = KillTimer(Some(self.hwnd), IDLE_TRIM_TIMER);
            },
            idle_trim::Timer::Keep => {}
        }
    }

    /// [`IDLE_TRIM_TIMER`] ran out: the renderer gives back what it keeps between drawings
    /// if nothing has drawn since ([`idle_trim`]).
    fn on_idle_trim_timer(&mut self) {
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), IDLE_TRIM_TIMER) };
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
            // SAFETY: this window is ours. Failure just leaves the first trim.
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    DRIVER_TRIM_TIMER,
                    idle_trim::DRIVER_DELAY.as_millis() as u32,
                    None,
                );
            }
        }
    }

    /// Run once after an idle trim, never again until another drawing
    /// and a full idle period. Skip it if a new capture has started.
    fn on_driver_trim_timer(&mut self) {
        // SAFETY: this window and its timer belong to this thread.
        let _ = unsafe { KillTimer(Some(self.hwnd), DRIVER_TRIM_TIMER) };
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
        // SAFETY: our own window, on this thread; no callback, so WM_TIMER is posted to it.
        // Setting it again restarts it. If it fails, the tool is written as Core ends.
        unsafe {
            SetTimer(
                Some(self.hwnd),
                TOOL_TIMER,
                TOOL_WRITE_DELAY.as_millis() as u32,
                None,
            )
        };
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
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), TOOL_TIMER) };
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
        self.write_setting("screenshots", "last_tool", &value, move |s| {
            s.screenshots.last_tool == last
        });
    }

    /// Opens an editor window on `picture`, saved as `file` if it was, centred on the
    /// monitor of `near` (the corner card's area). Each call opens its own window
    /// (TODO: observe Snipping Tool's "Multiple windows").
    pub fn open_editor(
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
    pub fn external_clip(&mut self, path: PathBuf) -> Result<(), &'static str> {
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
                    app.tell_open_problem(line);
                }
            },
        );
        if let Err(e) = spawned {
            warn!("open: cannot start decode thread: {e}");
            self.tell_open_problem(crate::open_picture::OPEN_BUSY);
        }
    }

    fn tell_open_problem(&mut self, line: &'static str) {
        self.show_toast(
            self.toast_area(),
            ToastSays::Say(snip_render::ToastKind::Problem, line),
        );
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
                    let failed = move |e: String| {
                        mb.send(Event::Call(Box::new(move |app: &mut App| {
                            app.editor_folder_failed(hwnd, &e);
                        })));
                    };
                    if let Err(e) = self
                        .screenshots_folder()
                        .and_then(|f| open_folder(f, failed))
                    {
                        self.editor_folder_failed(hwnd, &e);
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
    fn editor_folder_failed(&self, hwnd: isize, _why: &str) {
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
            // Same instance as facet-video's link::instance_name.
            // A headless test has its own data directory even with a live helper.
            #[cfg(test)]
            let dir = Some(self.data_dir.clone().into_os_string());
            #[cfg(not(test))]
            let dir = snip_win::test_var_os!(DATA_DIR_VAR).filter(|d| !d.is_empty());
            let name = dir.as_deref().map_or_else(
                || "snip-video".to_owned(),
                |d| format!("snip-video-{}", snip_ipc::data_dir_instance(Path::new(d))),
            );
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
        if !may_quit(unsaved) {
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
                    self.settings.recording_offered() && !self.recording() && !self.busy();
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

    /// A capture holds the keys and the windows: the overlay is open, or a recording runs
    ///. New settings wait for its end ([`App::apply`]).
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

    /// Starts recording what the overlay chose ([`crate::start_recording`]).
    pub(crate) fn start_recording(
        &mut self,
        selection: RecordSelection,
    ) -> Result<(), RecordRefusal> {
        self.start_recording_with(selection, RecordOptions::default())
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
        if !self.settings.recording_offered() {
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
        self.stop_session_timer();
        let came = self.session_notices_come;
        if !came {
            match (self.session_notices)(self.hwnd) {
                Ok(()) => self.session_notices_come = true,
                Err(e) => {
                    warn!("session notices: cannot register ({e}); asked again later");
                    self.session_refused = self.session_refused.saturating_add(1);
                    let wait = snip_win::session_notice_retry(self.session_refused);
                    let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
                    // SAFETY: our own window, on this thread; without a callback the timer
                    // posts WM_TIMER to it (`dispatch_message`).
                    if unsafe { SetTimer(Some(self.hwnd), SESSION_TIMER, ms, None) } == 0 {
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

    fn stop_session_timer(&self) {
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), SESSION_TIMER) };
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
        let offered = self.settings.recording_offered();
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
        let area = self.toast_area();
        self.show_toast(
            area,
            ToastSays::Say(snip_render::ToastKind::Problem, ALREADY_RUNNING),
        );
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
            self.stop_warm_timer();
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
            self.settings.recording_offered(),
            self.settings.recording.game_mode,
        ) {
            let monitors = snip_win::monitors()
                .map(|l| l.monitors().iter().map(|m| m.bounds).collect::<Vec<_>>())
                .ok()
                .filter(|ms| ms.contains(&monitor))
                .unwrap_or_else(|| vec![monitor]);
            // Principle 6: positive live foreground check at the moment quiet game recording
            // commits. If foreground moved away (null, another app, or Facet itself), fail
            // closed without starting a recording.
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
        // Without the prefix's sessions, after a quiet spell: the sessions are made now,
        // after everything that changes the screen went (the last overlay, the toast, the
        // menus), and the first frame is painted ahead while they wait for the compositor's
        // first frame; the freeze then takes it from them ([`prefix_warm::cold_open_overlaps`]).
        let overlap = prefix_warm::cold_open_overlaps(warm.is_some(), check.is_some())
            && self.prefix_warm.on_prefix(Instant::now());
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
        overlay.set_extractor_options(ExtractorOptions {
            auto_copy: t.extractor_auto_copy,
            remove_line_breaks: t.extractor_remove_line_breaks,
        });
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
        // card for good, so a cancelled capture does not bring it back (screen session 13,
        // 2026-12-11: the open no slower, confirm to clipboard 1.88-1.97 ms against 2.47-2.71).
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
            let options = ExtractorOptions {
                auto_copy: t.extractor_auto_copy,
                remove_line_breaks: t.extractor_remove_line_breaks,
            };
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
            log_freeze_timing(index, note.timing());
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
                }
                if closed {
                    let area = region_bounds(&region);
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
            self.remember(|s| s.screenshots.set_area(area));
            {
                let value = format!("\"{}\"", area.as_str());
                self.write_setting("screenshots", "mode", &value, move |s| {
                    s.screenshots.mode == area
                });
            }
        }
        if quick_changed {
            self.remember(|s| s.screenshots.quick_markup = quick_markup);
            let value = if quick_markup { "true" } else { "false" };
            self.write_setting("screenshots", "quick_markup", value, move |s| {
                s.screenshots.quick_markup == quick_markup
            });
        }
    }

    fn remember_copy_on_click(&mut self, on: bool) {
        self.remember(|s| s.screenshots.picker_copy_on_click = on);
        let format = self.settings.screenshots.picker_copy_format;
        for e in &self.editors {
            e.set_picker_options(on, format);
        }
        let value = if on { "true" } else { "false" };
        self.write_setting("screenshots", "picker_copy_on_click", value, move |s| {
            s.screenshots.picker_copy_on_click == on
        });
    }

    /// The Text extractor's switches changed on its bar: each one that did is remembered in
    /// the settings file's `[text]` (`extractor_auto_copy`, `extractor_remove_line_breaks`),
    /// as [`App::remember_copy_on_click`] writes its own.
    fn remember_extractor(&mut self, options: ExtractorOptions) {
        let value = |on: bool| if on { "true" } else { "false" };
        if self.settings.text.extractor_auto_copy != options.auto_copy {
            let on = options.auto_copy;
            self.remember(|s| s.text.extractor_auto_copy = on);
            self.write_setting("text", "extractor_auto_copy", value(on), move |s| {
                s.text.extractor_auto_copy == on
            });
        }
        if self.settings.text.extractor_remove_line_breaks != options.remove_line_breaks {
            let on = options.remove_line_breaks;
            self.remember(|s| s.text.extractor_remove_line_breaks = on);
            self.write_setting(
                "text",
                "extractor_remove_line_breaks",
                value(on),
                move |s| s.text.extractor_remove_line_breaks == on,
            );
        }
    }

    /// Both Settings and the Start bar send only their explicit choices here.
    /// Write even a repeated value to repair a wrong key or retry a refused save.
    pub(crate) fn remember_record_sound(&mut self, audio: AudioChanges) {
        let now = crate::vblank_guard::qpc_now();
        let newer = |choice: &AudioChoice, last| choice.at > last && choice.at <= now;
        let value = |on: bool| if on { "true" } else { "false" };
        if let Some(click) = audio
            .system_sound
            .filter(|c| newer(c, self.system_sound_at))
        {
            self.system_sound_at = click.at;
            self.remember(|s| s.recording.system_sound = click.value);
            self.write_setting("recording", "system_sound", value(click.value), move |s| {
                s.recording.system_sound == click.value
            });
        }
        if let Some(click) = audio.microphone.filter(|c| newer(c, self.microphone_at)) {
            self.microphone_at = click.at;
            self.remember(|s| s.recording.microphone = click.value);
            self.write_setting("recording", "microphone", value(click.value), move |s| {
                s.recording.microphone == click.value
            });
        }
    }

    /// The overlay's hint "Hold Ctrl to look closer" showed, or Ctrl showed the lens: its
    /// count is remembered in the settings file (`[screenshots] magnifier_hint_shown`), as
    /// [`App::remember_copy_on_click`] writes its own.
    fn remember_magnifier_hint(&mut self, times: u8) {
        if self.settings.screenshots.magnifier_hint_shown == times {
            return;
        }
        self.remember(|s| s.screenshots.magnifier_hint_shown = times);
        self.write_setting(
            "screenshots",
            "magnifier_hint_shown",
            &times.to_string(),
            move |s| s.screenshots.magnifier_hint_shown == times,
        );
    }

    /// The overlay's hint "Scroll to pick a larger or smaller part" showed, or the wheel
    /// stepped a zone's level: its count is remembered in the settings file (`[screenshots]
    /// zones_hint_shown`), as [`App::remember_magnifier_hint`] writes its own.
    fn remember_zones_hint(&mut self, times: u8) {
        if self.settings.screenshots.zones_hint_shown == times {
            return;
        }
        self.remember(|s| s.screenshots.zones_hint_shown = times);
        self.write_setting(
            "screenshots",
            "zones_hint_shown",
            &times.to_string(),
            move |s| s.screenshots.zones_hint_shown == times,
        );
    }

    /// A pin showed its hint "Ctrl + scroll to zoom", or a pin was zoomed: the count is remembered
    /// in the settings file (`[screenshots] pin_hint_shown`), as
    /// [`App::remember_magnifier_hint`] writes its own.
    fn remember_pin_hint(&mut self, times: u8) {
        if self.settings.screenshots.pin_hint_shown == times {
            return;
        }
        self.remember(|s| s.screenshots.pin_hint_shown = times);
        self.write_setting(
            "screenshots",
            "pin_hint_shown",
            &times.to_string(),
            move |s| s.screenshots.pin_hint_shown == times,
        );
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
        value: &str,
        ok: impl Fn(&Settings) -> bool + Send + 'static,
    ) {
        let edit = snip_settings::Edit::Set {
            section,
            key,
            value: value.to_owned(),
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
            let settled = frozen.settle_for_output(region_bounds(&region));
            for (index, note) in frozen.notes().iter().enumerate() {
                let clean = note.clean();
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
                        self.unread(id, region_bounds(&region), save_as, pin);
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
            bounds: region_bounds(&region),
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

    /// The picture of `r` is back: copies it without waiting for the clipboard, saves it
    /// and has the toast and the card wait for the clipboard's answer.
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
            let area = self.toast_area();
            self.show_toast(
                area,
                ToastSays::Say(
                    snip_render::ToastKind::Problem,
                    crate::record_flow::CANNOT_OPEN,
                ),
            );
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
        snip_output::save_as_dialog(0, suggested)
    }

    // ---------- Pins ----------

    /// How many pictures are pinned to the screen (the tray menu's "Close all pins (N)").
    pub fn pin_count(&self) -> usize {
        self.pins.count()
    }

    /// Closes every pin, each fading out (the tray menu's and the pin menu's "Close all
    /// pins").
    pub fn close_all_pins(&mut self) {
        self.pins.close_all();
    }

    /// Hides every pin (the tray menu's "Hide pins", the pin menu's "Hide all pins"): each
    /// fades out, keeping its place, until [`App::show_pins`] or a new pin. A pin's menu
    /// leaves with them.
    pub fn hide_pins(&mut self) {
        if let Some((_, menu)) = &self.pin_menu {
            menu.leave();
        }
        self.pins.hide_all();
    }

    /// Shows the hidden pins again where they were (the tray menu's "Show pins (N)").
    pub fn show_pins(&mut self) {
        self.pins.show_all();
    }

    /// Brings back the last pin closed (the pin menu's and the tray menu's "Restore closed
    /// pin", Ctrl+Shift+T on a pin): its PNG decoded off this thread, then shown where it
    /// was, at its zoom and opacity, with a new pin's motion. Once: it is taken now.
    pub fn restore_pin(&mut self) {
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
    /// clipboard, read and decoded off this thread ([`snip_output::paste_image`]), then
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
        let (monitor, scale_percent) = snip_win::monitors()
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
            ));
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
        let work = snip_render::window::transient::work_area_for(monitor)
            .ok()
            .and_then(|(work, _)| work.intersect(&monitor))
            .unwrap_or(monitor);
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
        // The pointer's shape before and after, for the log: a change while the pin's windows
        // show is the suspected cause of a pin's rare 9.4 ms more (so the closing overlay
        // lets clicks through only after the pin is made, [`Overlay::hand_back_now`]).
        let pointer = snip_win::cursor_state().map(|c| c.handle);
        // The pin and its saved picture need the same final pixels.
        let bounds = region_bounds(&region);
        if frozen.clean_pending() {
            frozen.settle_for_output(bounds);
        }
        let pinned = match self.overlay.as_ref() {
            Some(overlay) => {
                let renderer = overlay.renderer();
                let mut images = Vec::new();
                let mut failed = None;
                for m in frozen.layout().monitors() {
                    if let (Some(_), Some(texture)) =
                        (m.bounds.intersect(&bounds), frozen.texture(m.id))
                    {
                        match renderer.texture_image(texture) {
                            Ok(image) => images.push((
                                image,
                                Point {
                                    x: m.bounds.left,
                                    y: m.bounds.top,
                                },
                            )),
                            Err(e) => failed = Some(e),
                        }
                    }
                }
                match failed {
                    Some(e) => Err(e),
                    None => {
                        let parts: Vec<_> = images.iter().map(|(i, at)| (i, *at)).collect();
                        self.pins
                            .pin(&renderer, &parts, drawing.as_ref(), &region, &[])
                    }
                }
            }
            None => Err(WinError::new(
                "pin: no renderer",
                windows::Win32::Foundation::E_FAIL.0,
            )),
        };
        match pinned {
            Ok(pin) => {
                let ms = ms_since(started);
                let pointer_changed = snip_win::cursor_state().map(|c| c.handle) != pointer;
                info!(pin = pin.0, ms, pointer_changed, "capture: pinned");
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
        let Some((path, format)) = snip_output::save_as_dialog(owner, &suggested) else {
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
        let (monitor, scale_percent) = snip_win::monitors()
            .ok()
            .map(|l| {
                let m = l.nearest(centre);
                (m.bounds, m.scale_percent)
            })
            .unwrap_or((
                Rect {
                    left: centre.x,
                    top: centre.y,
                    right: centre.x + 1,
                    bottom: centre.y + 1,
                },
                100,
            ));
        let work = snip_render::window::transient::work_area_for(monitor)
            .ok()
            .and_then(|(work, _)| work.intersect(&monitor))
            .unwrap_or(monitor);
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

    /// Applies settings already flushed, read and parsed off the UI thread
    /// ([`SettingsReloader::load`]). If Core queued a newer `write_setting` while the snapshot
    /// was in flight, drops the stale snapshot and schedules a fresh off-thread reload instead
    /// of reverting Core's newer in-memory choice.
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
        let ms = u32::try_from(SETTINGS_SECOND_LOOK.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: our own window, on this thread; without a callback the timer posts
        // WM_TIMER to it (`dispatch_message`). Set again, it starts over.
        if unsafe { SetTimer(Some(self.hwnd), SETTINGS_TIMER, ms, None) } == 0 {
            warn!("settings: cannot set the timer to read the file again");
        }
    }

    fn stop_settings_timer(&self) {
        // SAFETY: our own window, on this thread. Fails harmlessly when no timer is set.
        let _ = unsafe { KillTimer(Some(self.hwnd), SETTINGS_TIMER) };
    }

    /// [`SETTINGS_TIMER`] ran out: the second look, off this thread.
    fn on_settings_timer(&mut self) {
        self.stop_settings_timer();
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
            self.stop_settings_timer();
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
        self.settings_toast(line);
    }

    /// Tells the user that the settings file cannot be read, once until it can be again.
    fn tell_unreadable(&mut self) {
        if !std::mem::replace(&mut self.unreadable_told, true) {
            self.settings_toast(if self.settings_unreadable {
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
                self.settings_toast(SETTINGS_NOT_SAVED);
            }
        }
    }

    pub(crate) fn open_with_failed(&mut self) {
        if self.open_with.status(false) == snip_ipc::OpenWithState::Failed
            && !self.capture_in_progress()
        {
            self.settings_toast("Couldn’t update Open with. Try again in Settings");
        }
    }

    fn settings_toast(&mut self, line: &'static str) {
        let area = self.toast_area();
        self.show_toast(area, ToastSays::Say(snip_render::ToastKind::Problem, line));
    }

    /// Applies `new`, the settings file read again; only what changed is touched. Keys are
    /// registered again only where their binding or switch changed; a key another program
    /// holds is left out and reported, the others apply. While a capture is under way
    /// ([`App::capture_in_progress`]) nothing is touched but `[text] pen_hides_words`: the
    /// settings are kept and applied when it ends, and the report says `deferred`.
    pub fn apply(&mut self, mut new: Settings) -> Applied {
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
            self.system.borrow_mut().take_over_snips();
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
                let command = match item {
                    TrayItem::Shortcuts => TrayCommand::PauseToggle,
                    TrayItem::NewScreenshot => TrayCommand::New,
                    TrayItem::NewRecording => TrayCommand::Record,
                    TrayItem::TextExtractor => TrayCommand::TextExtractor,
                    TrayItem::OpenFacet => TrayCommand::Home,
                    TrayItem::Settings => TrayCommand::Settings,
                    TrayItem::Quit => TrayCommand::Quit,
                    TrayItem::ClosePins => {
                        mb.send(Event::Call(Box::new(|app: &mut App| app.close_all_pins())));
                        return;
                    }
                    TrayItem::EndClickThrough => {
                        mb.send(Event::Call(Box::new(|app: &mut App| {
                            app.pins.end_click_through();
                        })));
                        return;
                    }
                    TrayItem::RestorePin => {
                        mb.send(Event::Call(Box::new(|app: &mut App| app.restore_pin())));
                        return;
                    }
                    TrayItem::PinClipboard => {
                        mb.send(Event::Call(Box::new(|app: &mut App| {
                            app.pin_clipboard();
                        })));
                        return;
                    }
                    TrayItem::HidePins => {
                        mb.send(Event::Call(Box::new(|app: &mut App| app.hide_pins())));
                        return;
                    }
                    TrayItem::ShowPins => {
                        mb.send(Event::Call(Box::new(|app: &mut App| app.show_pins())));
                        return;
                    }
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
            self.settings.recording_offered(),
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
    (s.area() != mode, s.quick_markup != quick_markup)
}

/// The capture bar's Snip and Record switch for the capture `start` opens: offered while
/// recording is on ([`Settings::recording_offered`], read at each capture, so a change made
/// while Core runs shows at the next one), on its Record side for a Record trigger.
fn offer_video(overlay: &mut Overlay, settings: &Settings, start: Start) {
    overlay.set_video(
        settings.recording_offered(),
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
    let max = snip_geometry::Size {
        w: MAX_BITMAP_SIDE,
        h: MAX_BITMAP_SIDE,
    };
    let fitted = snip_render::thumbnail(&b, max);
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
/// are bound only while recording is on (`record`, [`Settings::recording_offered`]):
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
        let t = note.timing();
        info!(
            monitor = index,
            method = ?note.method,
            dda_pointer_updated = pointer.map(|p| p.updated),
            dda_pointer_separate = pointer.map(|p| p.separate),
            pointer_drawn_here = pointer.map(|p| p.drawn_here),
            pointer_in_picture = note.pointer_in_picture(),
            pointer_avoided = note.pointer_avoided(),
            clean_ms = note.clean().ms(),
            replaced = note.clean().ms().is_some(),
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
            MAILBOX.with(|cell| {
                if let Ok(slot) = cell.try_borrow()
                    && let Some(mailbox) = slot.as_ref()
                {
                    mailbox.send(Event::ClipboardChanged);
                }
            });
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
                MAILBOX.with(|cell| {
                    if let Ok(slot) = cell.try_borrow()
                        && let Some(mailbox) = slot.as_ref()
                    {
                        let events = close
                            .into_iter()
                            .chain(stop)
                            .chain(unlocked)
                            .chain(on)
                            .chain(back);
                        events.for_each(|e| mailbox.send(e));
                    }
                });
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
                    MAILBOX.with(|cell| {
                        if let Ok(slot) = cell.try_borrow()
                            && let Some(mailbox) = slot.as_ref()
                        {
                            mailbox.send(Event::AskUnsaved);
                        }
                    });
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
    /// Open in editor.
    Edit,
    /// Zoom 100% (Ctrl+0).
    Zoom100,
    /// Zoom in or out this many steps (Ctrl+plus, Ctrl+minus).
    ZoomBy(i32),
    /// The opacity, in percent (the menu's slider).
    Opacity(u8),
    /// Close.
    Close,
    /// Close all pins.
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
mod tests {
    mod administrator_keys;
    mod recovery;

    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        PBT_APMSUSPEND, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
    };

    #[test]
    fn tray_menu_clears_before_a_new_recording_only_when_it_can_start() {
        assert!(menu_capture(TrayCommand::Record, true));
        assert!(!menu_capture(TrayCommand::Record, false));
        assert!(menu_capture(TrayCommand::New, false));
        assert!(menu_capture(TrayCommand::TextExtractor, false));
        assert!(!menu_capture(TrayCommand::Home, true));
    }

    #[test]
    fn startup_warns_only_about_the_latest_settings_it_could_use() {
        let good = "[general]\nfirst_run_done = true\n";
        let wrong = "[general]\nfirst_run_done = true\ntray_icon = 1\n";
        for initial in [Some(Unreadable::Broken), Some(Unreadable::Refused), None] {
            for next in [Some(good), Some(wrong), Some("["), None] {
                let mut file = StartupFile {
                    loaded: None,
                    wrong: if initial.is_none() {
                        vec!["recording.fps".to_owned()]
                    } else {
                        Vec::new()
                    },
                    unreadable: initial,
                };
                let original = file.wrong.clone();
                let result = file.after_watch(next.map(Arc::from));
                if next == Some(good) || next == Some(wrong) {
                    let (read, text) = result.unwrap();
                    assert_eq!(text.as_ref(), next.unwrap());
                    assert_eq!(file.unreadable, None);
                    assert_eq!(file.wrong, read.wrong);
                    if next == Some(good) {
                        assert!(file.wrong.is_empty());
                    } else {
                        assert_eq!(file.wrong, ["general.tray_icon"]);
                    }
                } else {
                    assert!(result.is_none());
                    assert_eq!(file.unreadable, initial);
                    assert_eq!(file.wrong, original);
                }
            }
        }
    }

    #[test]
    fn startup_only_reuses_identical_settings_that_needed_no_repairs() {
        let dir = app_test_path("unchanged-settings");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let good =
            "[general]\nfirst_run_done = true\npaused = true\n[screenshots]\nlast_tool = 'blur'\n";
        let edited = "[general]\nfirst_run_done = true\npaused = false\n";
        for (old, next, reuse) in [
            (good, Some(good), true),
            (good, Some(edited), false),
            (good, Some("["), false),
            (good, None, false),
            ("[", Some("["), false),
        ] {
            std::fs::write(&path, old).unwrap();
            let mut start = settings_at_start(&path, true);
            let mut reread = next.map(Arc::from);
            let same = start.file.take_unchanged(&mut reread);
            assert_eq!(same.is_some(), reuse);
            assert!(start.file.loaded.is_none());
            if reuse {
                assert!(reread.is_none());
                assert_eq!(same.as_deref(), Some(good));
                assert!(start.settings.general.paused);
                assert_eq!(start.last_tool, Some(ToolName::Blur));
                assert!(start.baseline.is_some());
            } else {
                assert_eq!(reread.as_deref(), next);
                let result = start.file.after_watch(reread);
                assert_eq!(result.is_some(), next == Some(edited));
                if let Some((changed, _)) = result {
                    assert!(!changed.settings.general.paused);
                }
            }
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn startup_distinguishes_a_missing_first_run_key_from_false() {
        let dir = app_test_path("first-run-key");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        for ran_before in [false, true] {
            for file in [
                None,
                Some(""),
                Some("[general]\nfirst_run_done = false\n"),
                Some("[general]\nfirst_run_done = true\n"),
                Some("[general]\nfirst_run_done = 'true'\n"),
                Some("[general]\n'first_run_done' = true\ntray_icon = 1\n"),
                Some("[general]\nfirst_run_done = false\n[recording]\nfps = '24'\n"),
            ] {
                if let Some(text) = file {
                    std::fs::write(&path, text).unwrap();
                }
                let expected = snip_settings::first_run(file, ran_before);
                let start = settings_at_start(&path, ran_before);
                let done = matches!(expected, FirstRun::Done | FirstRun::ExistingInstall);
                assert_eq!(start.first_run_done, done, "{file:?}, logs {ran_before}");
                assert_eq!(start.settings.general.first_run_done, done);
                let reusable = matches!(expected, FirstRun::Done | FirstRun::NotDone)
                    && start.file.wrong.is_empty();
                assert_eq!(start.file.loaded.as_deref(), file.filter(|_| reusable));
                if matches!(expected, FirstRun::Done | FirstRun::NotDone) {
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), file.unwrap());
                }
                std::fs::remove_file(&path).unwrap();
            }
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    /// [`windows_close_reason`] of a message that says nothing about the display's state.
    fn overlay_close_reason(msg: u32, wparam: usize) -> Option<CloseReason> {
        windows_close_reason(msg, wparam, None)
    }

    /// Core started again during a recording (its restart after a crash): it finds the
    /// recording by itself and stops it when the session locks.
    #[test]
    fn a_core_started_during_a_recording_stops_it_at_the_lock() {
        use snip_ipc::{MicState, RecState, VideoReply, VideoRequest};
        let dir = app_test_path("restarted");
        let _ = std::fs::remove_dir_all(&dir);
        let core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-restarted", std::process::id());
        // The helper the earlier Core left recording.
        let (tx, asked) = mpsc::channel();
        let tx = Mutex::new(tx);
        let _helper = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&core_pipe),
            move |r| {
                let _ = tx.lock().unwrap().send(r);
                VideoReply::State {
                    state: RecState::Recording {
                        elapsed_ms: 60_000,
                        mic: MicState::On,
                    },
                }
            },
        )
        .unwrap();
        let mut options = Options::headless(Box::new(Values::default()));
        options.core_pipe = core_pipe;
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !app.recording() && Instant::now() < end {
            assert!(app.pump());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.recording(),
            "the new Core never learned of the recording"
        );
        app.handle_event(Event::StopRecording("the session locked"));
        let wait = Duration::from_secs(5);
        let got = [asked.recv_timeout(wait), asked.recv_timeout(wait)];
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, [Ok(VideoRequest::Report), Ok(VideoRequest::Stop)]);
    }

    /// The PC locks, or Facet quits, before the helper has said whether an earlier Core's
    /// recording runs: the Stop or Finish goes out all the same. Locked already when Core
    /// starts: it stops what it finds.
    #[test]
    fn what_ends_a_recording_is_not_lost_while_core_still_asks() {
        use snip_ipc::{MicState, RecState, VideoReply, VideoRequest};
        for (n, end) in ["lock", "quit", "locked"].into_iter().enumerate() {
            let dir = app_test_path("asking");
            let _ = std::fs::remove_dir_all(&dir);
            let core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-asking{n}", std::process::id());
            let (tx, asked) = mpsc::channel();
            let tx = Mutex::new(tx);
            let _helper = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
                &snip_ipc::video_pipe_name(&core_pipe),
                move |r| {
                    let _ = tx.lock().unwrap().send(r);
                    VideoReply::State {
                        state: RecState::Recording {
                            elapsed_ms: 60_000,
                            mic: MicState::On,
                        },
                    }
                },
            )
            .unwrap();
            let mut options = Options::headless(Box::new(Values::default()));
            options.core_pipe = core_pipe;
            if end == "locked" {
                options.session_locked = || Some(true);
            }
            let mut app =
                App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
            // The answer may lie in the mailbox already; Core has not seen it yet.
            match end {
                "lock" => app.handle_event(Event::StopRecording("the session locked")),
                "quit" => app.shutdown(),
                _ => {
                    let until = Instant::now() + Duration::from_secs(5);
                    while !app.recording() && Instant::now() < until {
                        assert!(app.pump());
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
            let wait = Duration::from_secs(5);
            let got = [asked.recv_timeout(wait), asked.recv_timeout(wait)];
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
            let last = match end {
                "quit" => VideoRequest::Finish,
                _ => VideoRequest::Stop,
            };
            let mut want = [Ok(VideoRequest::Report), Ok(last)];
            if end == "quit" && got[0] == want[1] {
                // Core asks the question on another thread, and the Finish may overtake it.
                want.reverse();
            }
            assert_eq!(got, want, "{end}");
        }
    }

    /// While the session is locked no notice of a capture or a recording goes to Windows,
    /// which would show it on the lock screen; at the unlock the newest comes, once.
    #[test]
    fn a_locked_session_gets_its_notices_at_the_unlock() {
        use snip_ipc::{RecState, StopReason};
        struct Spy(Arc<Mutex<Vec<u64>>>);
        impl Notifier for Spy {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, notice: Notice) {
                self.0.lock().unwrap().push(notice.capture);
            }
            fn withdraw(&mut self, _capture: u64) {}
        }
        // Locked by a notice, or already when Core starts.
        for at_start in [false, true] {
            let dir = app_test_path("lock-notices");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("settings.toml");
            std::fs::write(
                &path,
                "[general]\nfirst_run_done = true\n[screenshots]\nnotification = \"windows\"\n",
            )
            .unwrap();
            let shown = Arc::new(Mutex::new(Vec::new()));
            let spy = Spy(Arc::clone(&shown));
            let mut options = Options::headless(Box::new(Values::default()));
            options.notifier = Box::new(move |_, _, _, _| Some(Box::new(spy)));
            if at_start {
                options.session_locked = || Some(true);
            }
            let mut app = App::start_with(path, dir.join("data"), options).unwrap();
            if !at_start {
                app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
            }
            // A capture's notice, and those of two clips.
            let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
            app.last = Some(LastCapture::new(7, picture, false, true, true));
            app.show_preview();
            for clip in ["a.mp4", "b.mp4"] {
                app.on_recording_state(RecState::Finished {
                    job_id: None,
                    path: dir.join(clip),
                    duration_ms: 30_000,
                    stopped: StopReason::User,
                    without_sound: false,
                    thumbnail: None,
                    opened: false,
                });
            }
            app.show_toast(
                Rect::default(),
                ToastSays::Say(snip_render::ToastKind::Note, "x"),
            );
            app.show_waiting();
            assert_eq!(*shown.lock().unwrap(), [0u64; 0], "at start: {at_start}");
            assert!(app.toasts_said.is_empty());
            let newest = app.clips.back().unwrap().0;

            app.handle_event(Event::Unlocked);
            app.show_waiting();
            app.handle_event(Event::Unlocked);
            app.show_waiting();
            assert_eq!(*shown.lock().unwrap(), [newest, 7]);
            assert_eq!(app.toasts_said, ["x"]);
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Two clips end while the session is locked, the first one's copy answering last,
    /// before the unlock or after it: the newer one is told of.
    #[test]
    fn a_late_copy_never_hides_a_newer_clip_s_notice() {
        a_late_copy(true);
        a_late_copy(false);
    }

    fn a_late_copy(before_the_unlock: bool) {
        let dir = app_test_path("lock-order");
        let _ = std::fs::remove_dir_all(&dir);
        let waiting: Rc<RefCell<Option<CopyDone>>> = Rc::default();
        let slow = Rc::clone(&waiting);
        let mut options = Options::headless(Box::new(Values::default()));
        options.copy_file = Box::new(move |_, done| {
            slow.replace(Some(done));
        });
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        app.settings.screenshots.preview = true;
        app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
        let saved = |name: &str| Ending::Saved {
            path: dir.join(name),
            thumbnail: None,
            warning: None,
            quiet_game: false,
        };
        app.show_endings(vec![
            Ending::Copy {
                path: dir.join("a.mp4"),
                temporary: true,
            },
            saved("a.mp4"),
        ]);
        app.show_endings(vec![saved("b.mp4")]);
        let answer = waiting.take().expect("the copy was asked for");
        if !before_the_unlock {
            app.handle_event(Event::Unlocked);
        }
        answer(Ok(()));
        app.run_pending();
        if before_the_unlock {
            app.handle_event(Event::Unlocked);
        }
        let (id, _) = app.clip_card().expect("a card");
        let shown = app.clips.iter().find(|c| c.0 == id).map(|c| c.1.clone());
        assert_eq!(shown, Some(dir.join("b.mp4")));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows does not say whether the session is locked: nothing goes to Windows, and
    /// Facet's own card tells of a clip at once.
    #[test]
    fn an_unknown_lock_state_shows_facet_s_own_card() {
        struct Never;
        impl Notifier for Never {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, _: Notice) {
                panic!("a notice went to Windows");
            }
            fn withdraw(&mut self, _: u64) {}
        }
        let dir = app_test_path("lock-unknown");
        let _ = std::fs::remove_dir_all(&dir);
        let mut options = Options::headless(Box::new(Values::default()));
        options.notifier = Box::new(move |_, _, _, _| Some(Box::new(Never)));
        options.session_locked = || None;
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        app.settings.screenshots.preview = true;
        app.settings.screenshots.notification = Notification::Windows;
        app.show_endings(vec![Ending::Saved {
            path: dir.join("a.mp4"),
            thumbnail: None,
            warning: None,
            quiet_game: false,
        }]);
        assert!(app.clip_card().is_some());
        app.shutdown();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the menu keeps for its next opening ends with Core, not with the process: by
    /// then the graphics device can no longer be released safely.
    #[test]
    fn shutdown_lets_go_of_the_menu_icons() {
        let dir = app_test_path("menu-icons");
        let _ = std::fs::remove_dir_all(&dir);
        let options = Options::headless(Box::new(Values::default()));
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let kept = crate::tray_menu::keep_test_icons(&renderer);
        assert!(kept());
        app.shutdown();
        assert!(!kept());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Notices that came back from the notifier: the newest of each kind shows, at the
    /// unlock when the session is locked, and on Facet's own card when Windows does not say.
    #[test]
    fn notices_that_came_back_show_the_newest_of_each_kind() {
        thread_local!(static LOCK: Cell<Option<bool>> = const { Cell::new(Some(false)) });
        struct Spy(Arc<Mutex<Vec<u64>>>);
        impl Notifier for Spy {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, notice: Notice) {
                self.0.lock().unwrap().push(notice.capture);
            }
            fn withdraw(&mut self, _: u64) {}
        }
        let dir = app_test_path("came-back");
        let _ = std::fs::remove_dir_all(&dir);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let took = || std::mem::take(&mut *shown.lock().unwrap());
        let spy = Spy(Arc::clone(&shown));
        let mut options = Options::headless(Box::new(Values::default()));
        options.notifier = Box::new(move |_, _, _, _| Some(Box::new(spy)));
        options.session_locked = || LOCK.get();
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        app.settings.screenshots.preview = true;
        app.settings.screenshots.notification = Notification::Windows;
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
        app.next_capture = 9;
        for id in [7, 8] {
            app.last = Some(LastCapture::new(
                id,
                Arc::clone(&picture),
                false,
                true,
                true,
            ));
            assert!(app.show_card());
        }
        app.last = None;
        for name in ["a.mp4", "b.mp4"] {
            app.show_endings(vec![Ending::Saved {
                path: dir.join(name),
                thumbnail: None,
                warning: None,
                quiet_game: false,
            }]);
        }
        let ids = took();
        // The newest first, so that the order of coming back decides nothing.
        let all = |app: &mut App| {
            for &capture in ids.iter().rev() {
                let clip = (capture >= CLIP_IDS).then_some(ClipNotice::Message {
                    title: "t",
                    line: "l",
                });
                app.on_notification_returned(Notice {
                    receipt: None,
                    capture,
                    note: PreviewNote::None,
                    auto_save: true,
                    picture: Arc::clone(&picture),
                    copied_at: None,
                    clip,
                });
            }
            app.show_waiting();
        };
        LOCK.set(Some(true));
        all(&mut app);
        assert_eq!(took(), [0u64; 0]);
        app.handle_event(Event::Unlocked);
        let mut newest = took();
        newest.sort_unstable();
        assert_eq!(newest, [ids[1], ids[3]]);
        LOCK.set(None);
        app.run_pending();
        app.set_locked(false);
        all(&mut app);
        assert_eq!(took(), [0u64; 0]);
        assert_eq!(app.clip_card().map(|c| c.0), Some(ids[3]));
        app.shutdown();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn mic(value: bool) -> AudioChanges {
        AudioChanges {
            microphone: Some(AudioChoice::now(value)),
            system_sound: None,
        }
    }

    #[test]
    fn settings_status_queued_before_overlay_off_leaves_the_microphone_off() {
        let dir = scratch_dir("queued-audio");
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nfirst_run_done = true\n[recording]\nmicrophone = true\n",
        )
        .unwrap();
        let mut app = headless_app(&dir);
        let check = |app: &App, on| {
            app.settings_writer.flush();
            let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(saved.recording.microphone, on);
            assert_eq!(app.recording_audio().unwrap().microphone, on);
        };
        check(&app, true);
        // The last Settings click waits behind another write while the overlay saves off.
        let queued = mic(true);
        app.remember_record_sound(mic(false));
        check(&app, false);
        app.on_settings_file_changed();
        app.remember_record_sound(queued);
        check(&app, false);

        // A Settings click before the first reply also beats an earlier overlay click.
        let late_overlay = mic(false);
        app.remember_record_sound(mic(true));
        app.remember_record_sound(late_overlay);
        check(&app, true);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Core answers nothing while it is in a dialog. What Settings turned off meanwhile is
    /// off after it, also for a recording asked for after the click; what it turned on, and
    /// showed as not saved, stays off.
    #[test]
    fn a_dialog_in_core_does_not_lose_a_microphone_turned_off() {
        let dir = scratch_dir("dialog-audio");
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nfirst_run_done = true\n[recording]\nmicrophone = true\nsystem_sound = false\n",
        )
        .unwrap();
        let mut app = headless_app(&dir);
        app.run_pending();
        let handle = app.handle();
        let clicks = AudioChanges {
            system_sound: Some(AudioChoice::now(true)),
            ..mic(false)
        };
        // This thread runs no event until the answer is given up.
        let answer = std::thread::spawn(move || {
            crate::ipc_server::answer(&handle, snip_ipc::Request::SettingsStatus(clicks))
        });
        std::thread::sleep(Duration::from_millis(300));
        let (seen, recording) = mpsc::channel();
        let asked = app
            .handle()
            .post(move |a| seen.send(a.recording_audio()).unwrap());
        let reply = answer.join().unwrap();
        assert!(asked && matches!(reply, snip_ipc::Reply::Refused { .. }));
        app.run_pending();
        let recording = recording.recv().unwrap().unwrap();
        assert!(!recording.microphone && !recording.system_sound);
        app.settings_writer.flush();
        let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for microphone in [
            saved.recording.microphone,
            app.recording_audio().unwrap().microphone,
        ] {
            assert!(!microphone);
        }
        assert!(!saved.recording.system_sound && !app.recording_audio().unwrap().system_sound);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Core gets to a click only after Settings gave up on it (2 s) and showed the switch as
    /// off again: it stays off, and Settings hears that.
    #[test]
    fn a_microphone_turned_on_too_long_ago_stays_off() {
        let dir = scratch_dir("late-audio");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[recording]\nmicrophone = false\n").unwrap();
        let mut app = headless_app(&dir);
        app.run_pending();
        // Age the click and Core's starting timestamp together. The stale click still
        // has to be newer than the last choice or it would be ignored for another reason.
        let age = crate::vblank_guard::qpc_freq() * 1600 / 1000;
        app.microphone_at -= age;
        let mut stale = mic(true);
        stale.microphone.as_mut().unwrap().at -= age;
        assert!(stale.microphone.unwrap().at > app.microphone_at);
        for on in [false, true] {
            let click = if on { mic(true) } else { stale };
            let handle = app.handle();
            let answer = std::thread::spawn(move || {
                crate::ipc_server::answer(&handle, snip_ipc::Request::SettingsStatus(click))
            });
            while !answer.is_finished() {
                app.run_pending();
                std::thread::yield_now();
            }
            let refused = matches!(answer.join().unwrap(), snip_ipc::Reply::Refused { .. });
            assert_eq!(
                (refused, app.recording_audio().unwrap().microphone),
                (!on, on)
            );
        }
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_status_cannot_reverse_a_newer_overlay_audio_choice() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch_dir("late-audio-choice");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general]\nfirst_run_done = true\n[recording]\nmicrophone = true\nsystem_sound = true\n").unwrap();
        let mut app = headless_app(&dir);
        let earlier = mic(true);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        app.remember_record_sound(AudioChanges {
            system_sound: Some(AudioChoice::now(false)),
            ..mic(false)
        });
        app.settings_writer.flush();
        drop(held);
        let off = app.recording_audio().unwrap();
        assert!(!off.microphone && !off.system_sound);
        for at in [earlier.microphone.unwrap().at, 0, i64::MAX] {
            app.on_settings_file_changed();
            app.remember_record_sound(AudioChanges {
                microphone: Some(AudioChoice { value: true, at }),
                system_sound: None,
            });
            assert_eq!(app.recording_audio(), Some(off));
        }
        // A fresh system audio click and a stale microphone click in one batch.
        app.remember_record_sound(AudioChanges {
            system_sound: Some(AudioChoice::now(true)),
            ..earlier
        });
        let audio = app.recording_audio().unwrap();
        assert!(!audio.microphone && audio.system_sound);
        let late = mic(false);
        drop(app);
        let mut restarted = headless_app(&dir);
        restarted.remember_record_sound(late);
        assert!(restarted.recording_audio().unwrap().microphone);
        drop(restarted);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_status_confirms_the_next_recordings_audio_even_after_recovery() {
        use snip_ipc::Reply;
        let dir = scratch_dir("audio-status");
        let path = dir.join("settings.toml");
        let file = |value| {
            format!(
                "[general]\nfirst_run_done = true\n[recording]\nmicrophone = {value}\nsystem_sound = false\n"
            )
        };
        std::fs::write(&path, file("true")).unwrap();
        let mut app = headless_app(&dir);
        assert!(matches!(
            crate::ipc_server::status(&app),
            Reply::Status { audio: None, .. }
        ));
        let refresh = |app: &mut App, choice: Option<bool>| {
            let look = app.settings_reloader().load(None).unwrap();
            app.apply_reloaded_settings(look);
            if let Some(value) = choice {
                app.remember_record_sound(mic(value));
            }
            let Reply::Status { audio, .. } = crate::ipc_server::settings_status(app) else {
                panic!("no status");
            };
            let next = crate::record_flow::tests::next_job_audio(app.settings(), &dir.join("jobs"));
            assert_eq!(audio.map(|a| (a.microphone, a.system_sound)), Some(next));
            audio.unwrap().microphone
        };
        std::fs::write(&path, file("false")).unwrap();
        assert!(!refresh(&mut app, None));
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, file("true ")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        assert!(refresh(&mut app, None));
        std::fs::write(&path, file("'off'")).unwrap();
        assert!(refresh(&mut app, None));
        std::fs::write(&path, file("true")).unwrap();
        assert!(refresh(&mut app, None));
        std::fs::write(&path, "[").unwrap();
        app.remember_record_sound(mic(false));
        app.settings_writer.flush();
        std::fs::write(&path, file("true")).unwrap();
        assert!(!refresh(&mut app, None));
        assert!(
            refresh(&mut app, Some(true)),
            "explicit switch back to the saved value"
        );
        app.settings_writer.flush();
        std::fs::write(&path, file("'off'")).unwrap();
        assert!(!refresh(&mut app, Some(false)));
        app.settings_writer.flush();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("microphone = false")
        );
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A choice the settings file does not take is said once, and stays in use; what the
    /// file says after a later edit counts.
    #[test]
    fn a_choice_that_cannot_be_saved_is_said_once_and_stays_in_use() {
        let dir = app_test_path("not-saved");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "recording = 1\n").unwrap();
        let mut app = headless_app(&dir);
        app.toasts_said.clear();
        for microphone in [true, false, true] {
            app.remember_record_sound(mic(microphone));
            app.settings_writer.flush();
            app.run_pending();
        }
        assert!(app.settings.recording.microphone);
        let said = app.toasts_said.iter();
        assert_eq!(said.filter(|t| t.contains("save")).count(), 1);
        std::fs::write(&path, "[recording]\nmicrophone = false\n").unwrap();
        app.on_settings_file_changed();
        app.settings_writer.flush();
        assert!(!app.settings.recording.microphone);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "[recording]\nmicrophone = false\n");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file did not take a choice: it stays in use however often the same file is read,
    /// also with something else Core wrote into it, and a later edit of the file wins.
    #[test]
    fn a_refused_choice_outlasts_reads_of_the_same_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = app_test_path("refused-choice");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let file = |microphone: bool| {
            format!("[general]\nfirst_run_done = true\n[recording]\nmicrophone = {microphone}\n")
        };
        std::fs::write(&path, file(true)).unwrap();
        let mut app = headless_app(&dir);
        assert!(app.settings.recording.microphone);
        // Read before the choice, and handled after it.
        assert!(app.read_settings_off_thread(Event::SettingsRechecked));
        let late = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
        // Read and write are shared, a rename over it is not.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        app.remember_record_sound(mic(false));
        app.settings_writer.flush();
        drop(held);
        app.handle_event(late);
        while app.settings_reload_pending {
            let event = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
            app.handle_event(event);
        }
        assert!(!app.settings.recording.microphone, "the same file");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file(true));

        // Two choices of one key, the first taken: that one is no edit of somebody else's.
        app.write_choices(ModeName::Window, false);
        app.settings_writer.flush();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        app.write_choices(ModeName::Freeform, false);
        app.settings_writer.flush();
        drop(held);
        app.on_settings_file_changed();
        assert!(!app.settings.recording.microphone, "Core's own write");
        assert_eq!(app.settings.screenshots.mode, ModeName::Freeform);

        for microphone in [false, true] {
            std::fs::write(&path, file(microphone)).unwrap();
            app.on_settings_file_changed();
        }
        assert!(app.settings.recording.microphone, "a later edit");

        // The file was unreadable throughout the write. Only a change to this key counts.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        app.remember_record_sound(mic(false));
        app.settings_writer.flush();
        drop(held);
        assert!(!app.settings.recording.microphone);
        app.on_settings_file_changed();
        assert!(!app.settings.recording.microphone, "the last known file");
        std::fs::write(&path, format!("{}fps = 30\n", file(true))).unwrap();
        app.on_settings_file_changed();
        assert!(!app.settings.recording.microphone, "an unrelated edit");
        for microphone in [false, true] {
            std::fs::write(&path, file(microphone)).unwrap();
            app.on_settings_file_changed();
        }
        assert!(app.settings.recording.microphone, "a later microphone edit");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `facet.exe screenclip on` and `off` take effect at once, in the settings and in what
    /// Windows is told, and stay with the next read of the same file.
    #[test]
    fn screenclip_on_and_off_take_effect_without_a_restart() {
        let dir = app_test_path("screenclip-switch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general]\nfirst_run_done = true\n").unwrap();
        let mut app = headless_app(&dir);
        app.settings.shortcuts.always_win_shift_s = false;
        for (switch, on) in [(Switch::On, true), (Switch::Off, false), (Switch::On, true)] {
            app.on_command(Command::Screenclip(switch));
            for _ in 0..2 {
                let read = snip_settings::read(&std::fs::read_to_string(&path).unwrap());
                let saved = read.unwrap().settings.shortcuts.always_win_shift_s;
                let used = app.settings.shortcuts.always_win_shift_s;
                let told = screenclip::is_registered(app.system.borrow().store.as_ref());
                assert_eq!((saved, used, told), (on, on, on), "{switch:?}");
                app.on_settings_file_changed();
            }
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A choice that was saved goes with the file: one made again without the key gives the
    /// default, whichever of the write and the removal was looked at in between.
    #[test]
    fn a_saved_choice_goes_with_the_file() {
        let dir = app_test_path("saved-choice-gone");
        let path = dir.join("settings.toml");
        for (saw_the_write, saw_no_file) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let first_run = "[general]\nfirst_run_done = true\n";
            std::fs::write(
                &path,
                format!("{first_run}[recording]\nsystem_sound = true\n"),
            )
            .unwrap();
            let mut app = headless_app(&dir);
            app.remember_record_sound(AudioChanges {
                system_sound: Some(AudioChoice::now(false)),
                microphone: None,
            });
            app.settings_writer.flush();
            if saw_the_write {
                app.on_settings_file_changed();
            }
            assert!(!app.settings.recording.system_sound);
            std::fs::remove_file(&path).unwrap();
            if saw_no_file {
                app.on_settings_file_changed();
                assert!(!app.settings.recording.system_sound, "it stays in use");
            }
            std::fs::write(&path, first_run).unwrap();
            app.on_settings_file_changed();
            assert!(
                app.settings.recording.system_sound,
                "saw the write {saw_the_write}, saw no file {saw_no_file}"
            );
            drop(app);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file's `last_tool` edited by hand is the tool from then on: an older choice that
    /// waits to be written is not, and the file keeps the edit.
    #[test]
    fn a_last_tool_edited_in_the_file_is_never_written_back() {
        let dir = app_test_path("last-tool-edit");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let file = |tool: &str| {
            format!("[general]\nfirst_run_done = true\n[screenshots]\nlast_tool = \"{tool}\"\n")
        };
        std::fs::write(&path, file("pen")).unwrap();
        let mut app = headless_app(&dir);
        app.tools.chose(snip_draw::Tool::Highlighter);
        app.schedule_tool_write();
        assert!(app.tool_due.is_some());
        std::fs::write(&path, file("blur")).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.tools.last_name(), snip_settings::ToolName::Blur);
        app.schedule_tool_write();
        assert!(app.tool_due.is_none());
        app.shutdown();
        drop(app);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file("blur"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `last_tool` that comes into the file counts over an older choice that still waits,
    /// also when it names the tool in use, the default. An edit of another key does not.
    #[test]
    fn a_last_tool_that_comes_into_the_file_counts_also_as_the_default() {
        use snip_settings::ToolName;
        let dir = app_test_path("tool-default");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let first_run = "[general]\nfirst_run_done = true\n";
        std::fs::write(&path, first_run).unwrap();
        let mut app = headless_app(&dir);
        app.tools.chose(snip_draw::Tool::Pen);
        app.schedule_tool_write();
        std::fs::write(&path, format!("{first_run}[recording]\nfps = 30\n")).unwrap();
        app.on_settings_file_changed();
        assert!(app.tool_due.is_some(), "another key");
        assert_eq!(app.tools.last_name(), ToolName::Pen);
        let select = format!("{first_run}[screenshots]\nlast_tool = \"select\"\n");
        std::fs::write(&path, &select).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.tools.last_name(), ToolName::Select);
        assert!(app.tool_due.is_none());

        // Core's own write of a choice is no edit: the next choice still waits.
        app.tools.chose(snip_draw::Tool::Pen);
        app.write_last_tool();
        app.tools.chose(snip_draw::Tool::Blur);
        app.schedule_tool_write();
        app.on_settings_file_changed();
        assert_eq!(app.tools.last_name(), ToolName::Blur);
        app.shutdown();
        drop(app);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, select.replace("select", "blur"));

        // The tool it named as Core started is no news either.
        let mut app = headless_app(&dir);
        app.tools.chose(snip_draw::Tool::Pen);
        app.schedule_tool_write();
        std::fs::write(&path, format!("{saved}sound = false\n")).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.tools.last_name(), ToolName::Pen);
        assert!(app.tool_due.is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Pause that the first good file brings is taken over, and that file stays as it is.
    #[test]
    fn a_pause_the_file_brings_is_not_written_back() {
        let dir = app_test_path("pause-brought");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general\n").unwrap();
        let mut app = headless_app(&dir);
        std::fs::write(&path, "[general]\npaused=true\n").unwrap();
        app.on_settings_file_changed();
        assert!(app.is_paused());
        assert_eq!(app.settings_write_gen.load(Ordering::Acquire), 0);
        app.on_command(Command::Resume);
        assert_eq!(app.settings_write_gen.load(Ordering::Acquire), 1, "chosen");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first good file gets the pause chosen before it, once: a later edit stays, also
    /// while a recording holds the settings back.
    #[test]
    fn a_pause_chosen_without_a_file_is_written_once() {
        use snip_ipc::{MicState, RecState};
        let dir = app_test_path("pause-once");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general\n").unwrap();
        let mut app = headless_app(&dir);
        app.on_command(Command::Pause);
        app.on_recording_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::On,
        });
        let mut said = Vec::new();
        for _ in 0..2 {
            std::fs::write(&path, "[general]\npaused = false\n").unwrap();
            app.on_settings_file_changed();
            app.settings_writer.flush();
            said.push(std::fs::read_to_string(&path).unwrap());
        }
        app.on_recording_state(RecState::Discarded);
        app.run_pending();
        assert!(app.is_paused());
        assert_eq!(
            said,
            ["[general]\npaused = true\n", "[general]\npaused = false\n"]
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_clip_check_respects_deletion_and_a_changed_folder() {
        let dir = scratch_dir("clip-check");
        let mut app = headless_app(&dir);
        let clip = dir.join("clip.mp4");
        app.clips.push_back((1, clip.clone()));
        app.settings.recording.folder = dir.to_string_lossy().into_owned();
        app.reveal = Box::new(|_| panic!("revealed a missing clip"));
        app.copy_file = Box::new(|_, _| panic!("copied a missing clip"));
        let answer = |app: &mut App| loop {
            if let Event::Call(f) = app.events.recv_timeout(Duration::from_secs(3)).unwrap() {
                f(app);
                break;
            }
        };
        std::fs::write(&clip, b"clip").unwrap();
        std::fs::remove_file(&clip).unwrap();
        for action in [PreviewAction::Folder, PreviewAction::Copy] {
            app.on_clip_card(1, action);
            assert!(
                app.toasts_said.is_empty(),
                "the check is off the window thread"
            );
            answer(&mut app);
            assert_eq!(app.toasts_said.pop(), Some(crate::record_flow::CLIP_GONE));
        }
        std::fs::write(&clip, b"clip").unwrap();
        app.on_clip_card(1, PreviewAction::Folder);
        app.settings.recording.folder = dir.join("other").to_string_lossy().into_owned();
        answer(&mut app);
        assert_eq!(
            app.toasts_said.pop(),
            Some(crate::record_flow::CLIP_ELSEWHERE)
        );
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A temporary clip that ended before this Core heard of its recording is told of, and
    /// not copied: something newer may be on the clipboard. One this Core saw recording is.
    #[test]
    fn a_clip_of_an_earlier_run_is_told_of_and_not_copied() {
        use snip_ipc::{MicState, RecState, StopReason};
        for live in [false, true] {
            let dir = app_test_path("earlier-clip");
            let _ = std::fs::remove_dir_all(&dir);
            // A clip's path has no `..`, as in the real data folder.
            let dir = std::path::absolute(&dir).unwrap();
            let copies = Rc::new(Cell::new(0));
            let copied = Rc::clone(&copies);
            let mut options = Options::headless(Box::new(Values::default()));
            options.copy_file = Box::new(move |_, done| {
                copied.set(copied.get() + 1);
                done(Ok(()));
            });
            let mut app =
                App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
            if live {
                app.on_recording_state(RecState::Recording {
                    elapsed_ms: 1000,
                    mic: MicState::On,
                });
            }
            let folder = snip_ipc::temporary_recordings_folder(&dir.join("data"));
            app.on_recording_state(RecState::Finished {
                job_id: None,
                path: folder.join("Screen Recording 2026-12-01 101112.mp4"),
                duration_ms: 4000,
                stopped: StopReason::User,
                without_sound: false,
                thumbnail: None,
                opened: false,
            });
            app.run_pending();
            assert_eq!(copies.get(), i32::from(live));
            let (_, note) = app.clip_card().expect("its notice");
            let PreviewNote::ClipSaved { warning, temporary } = note else {
                panic!("another notice");
            };
            assert!(temporary, "nothing says it was saved");
            assert_eq!(warning.is_none(), live);
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Pause chosen while the settings file could not be read is written once it can be,
    /// over what the file says; until then nothing is, and nobody is told it failed.
    #[test]
    fn a_pause_chosen_without_a_file_is_kept() {
        let dir = app_test_path("pause-broken");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general\n").unwrap();
        let mut app = headless_app(&dir);
        app.on_command(Command::Pause);
        app.settings_writer.flush();
        app.run_pending();
        assert_eq!(app.toasts_said, [SETTINGS_UNREADABLE]);
        std::fs::write(&path, "[general]\npaused = false\n").unwrap();
        app.on_settings_file_changed();
        app.settings_writer.flush();
        assert!(app.is_paused());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "[general]\npaused = true\n");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn closed(id: u64, saving: bool) -> ClosedCapture {
        ClosedCapture {
            saving,
            ..ClosedCapture::new(id, Rect::default())
        }
    }

    /// Two captures finished because their overlay closed, each with its save still running:
    /// each says what became of it.
    #[test]
    fn each_closed_capture_says_what_became_of_it() {
        let dir = app_test_path("closed-two");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        for id in [4, 5] {
            let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
            let mut last = LastCapture::new(id, picture, false, true, true);
            last.saving = true;
            app.last = Some(last);
            app.closed.push(closed(id, true));
            app.stage = Stage::Copying(id);
            app.on_copied(id, Ok(()), Instant::now(), Default::default());
        }
        let failed = SaveOutcome::NeedsOtherFolder {
            kind: SaveFailure::DiskFull,
            reason: "the disk is full".to_owned(),
            stage: snip_output::SaveStage::Write,
            code: None,
        };
        app.on_saved(4, failed);
        app.on_saved(5, SaveOutcome::Saved(dir.join("a.png")));
        app.show_waiting();
        assert_eq!(app.toasts_said, [CLOSED_COPIED, CLOSED_COPIED_SAVED]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The clipboard is held by another program as a clip ends: Core goes on (it hears of a
    /// lock), and says what became of the clip once the clipboard has answered.
    #[test]
    fn a_clip_s_slow_copy_never_holds_core_up() {
        for (copied, says) in [
            (true, crate::record_flow::COPIED),
            (false, crate::record_flow::COPY_FAILED_TITLE),
        ] {
            let dir = app_test_path("slow-clip-copy");
            let _ = std::fs::remove_dir_all(&dir);
            let waiting: Rc<RefCell<Option<CopyDone>>> = Rc::default();
            let slow = Rc::clone(&waiting);
            let mut options = Options::headless(Box::new(Values::default()));
            options.copy_file = Box::new(move |_, done| {
                slow.replace(Some(done));
            });
            let mut app =
                App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
            app.show_endings(vec![Ending::Copy {
                path: dir.join("a.mp4"),
                temporary: true,
            }]);
            app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
            app.run_pending();
            assert!(app.locked == Some(true) && app.toasts_said.is_empty());
            app.handle_event(Event::Unlocked);

            let done = waiting.take().expect("the copy was asked for");
            std::thread::spawn(move || {
                done(if copied {
                    Ok(())
                } else {
                    Err(snip_output::ClipError::Busy)
                });
            })
            .join()
            .unwrap();
            assert!(app.toasts_said.is_empty());
            app.run_pending();
            assert_eq!(app.toasts_said, [says]);
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A capture finished because its overlay was closed says so, never "copied" when it was
    /// not, whatever `copied_toast` is, and after the unlock when the session is locked.
    #[test]
    fn a_capture_closed_from_outside_says_what_became_of_it() {
        for (failed, says) in [(false, CLOSED_COPIED), (true, CLOSED_NOT_COPIED)] {
            let dir = app_test_path("closed-copy");
            let _ = std::fs::remove_dir_all(&dir);
            let mut app = headless_app(&dir);
            app.settings.screenshots.copied_toast = false;
            app.set_locked(true);
            app.closed.push(closed(4, false));
            app.stage = Stage::Copying(4);
            let result = if failed {
                Err(snip_output::ClipError::Busy)
            } else {
                Ok(())
            };
            app.on_copied(4, result, Instant::now(), Default::default());
            app.show_waiting();
            assert!(app.toasts_said.is_empty(), "locked");
            app.set_locked(false);
            app.show_waiting();
            assert_eq!(app.toasts_said, [says]);
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A capture whose picture cannot be read back from the graphics card never goes without
    /// a word: it could not be copied, or saved when that was asked for. A pin shows its
    /// picture already, so it misses only its automatic save.
    #[test]
    fn a_capture_that_cannot_be_read_back_says_so() {
        use crate::{editor_window::SAVE_FAILED, record_flow::COPY_FAILED_TITLE};
        let dir = app_test_path("unread");
        let _ = std::fs::remove_dir_all(&dir);
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 64, 32)]).unwrap();
        for (pin, save_as, auto_save, says) in [
            (None, false, false, Some(COPY_FAILED_TITLE)),
            (None, false, true, Some(COPY_FAILED_TITLE)),
            (None, true, false, Some(SAVE_FAILED)),
            (Some(PinId(1)), false, true, Some(SAVE_FAILED)),
            (Some(PinId(1)), false, false, None),
        ] {
            let mut app = headless_app(&dir);
            app.settings.screenshots.copied_toast = false;
            app.settings.screenshots.auto_save = auto_save;
            app.fail_read = true;
            app.pin_delivery = pin;
            let picture = Bitmap::new(snip_geometry::Size { w: 64, h: 32 });
            let source = CaptureSource {
                parts: None,
                frozen: snip_capture::Frozen::from_pictures(
                    &renderer.device(),
                    &layout,
                    &[picture],
                )
                .unwrap(),
                read: None,
                attempt: None,
            };
            let region = Region::Rect(layout.monitors()[0].bounds);
            let output = if save_as {
                CaptureOutput::SaveAs
            } else {
                CaptureOutput::Image
            };
            app.deliver(region, None, output, source, true, true);
            assert!(app.reading.is_none() && app.stage == Stage::Idle);
            app.show_waiting();
            let expected: Vec<_> = says.into_iter().collect();
            assert_eq!(app.toasts_said, expected, "{pin:?} {save_as} {auto_save}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Something was copied after a capture, a clip or a pin asked for its own copy: that
    /// stays, and nothing says "couldn't copy" or "copied". The capture's card does not claim
    /// either, and a clip that is saved nowhere says where it is.
    #[test]
    fn a_newer_copy_is_no_failure() {
        let dir = app_test_path("newer-copy");
        let _ = std::fs::remove_dir_all(&dir);
        let mut options = Options::headless(Box::new(Values::default()));
        options.copy_file = Box::new(|_, done| done(Err(snip_output::ClipError::Newer)));
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        let newer = || Err(snip_output::ClipError::Newer);
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
        app.last = Some(LastCapture::new(4, picture, false, false, true));
        app.stage = Stage::Copying(4);
        app.waiting.toast = Some((Rect::default(), ToastSays::Copied));
        let lines = crate::logging::events(|| {
            app.on_copied(4, newer(), Instant::now(), Default::default());
        });
        assert!(lines.contains("stage=\"newer copy\""), "{lines}");
        assert!(app.waiting.toast.is_none() && !app.stage.holds_windows());
        let note = app.last.as_ref().map(LastCapture::note);
        assert_eq!(note, Some(PreviewNote::NewerCopy));
        // Finished because its overlay was closed.
        for (saved, says) in [(false, None), (true, Some(CLOSED_SAVED))] {
            app.closed.push(ClosedCapture {
                saved,
                ..closed(5, false)
            });
            app.stage = Stage::Copying(5);
            app.on_copied(5, newer(), Instant::now(), Default::default());
            app.show_waiting();
            assert_eq!(app.toasts_said.pop(), says);
        }
        // A clip copied from its notice, and one with auto-save off as it ends.
        app.copy_clip(&dir.join("a.mp4"), App::say_clip_copied);
        app.say_pin_copied(CopyEnd::Newer, Rect::default());
        app.show_endings(vec![
            Ending::Copy {
                path: dir.join("a.mp4"),
                temporary: true,
            },
            Ending::Saved {
                path: dir.join("a.mp4"),
                thumbnail: None,
                warning: None,
                quiet_game: false,
            },
        ]);
        app.run_pending();
        assert!(app.toasts_said.is_empty(), "{:?}", app.toasts_said);
        let still_here = crate::record_flow::still_here();
        assert!(app.clip_card().is_some_and(|(_, note)| matches!(
            note,
            PreviewNote::ClipSaved { warning: Some(w), .. } if w == still_here
        )));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The clipboard was given a capture's block before its picture failed to come: its
    /// answer, before or after the failure, decides what is said.
    #[test]
    fn an_unread_capture_the_clipboard_has_says_what_became_of_it() {
        use crate::{editor_window::SAVE_FAILED, record_flow::COPY_FAILED_TITLE};
        let dir = app_test_path("unread-handed");
        let _ = std::fs::remove_dir_all(&dir);
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 64, 32)]).unwrap();
        for answer_first in [true, false] {
            for (copied, auto_save, says) in [
                (true, false, None),
                (true, true, Some(SAVE_FAILED)),
                (false, false, Some(COPY_FAILED_TITLE)),
            ] {
                let mut app = headless_app(&dir);
                app.settings.screenshots.auto_save = auto_save;
                let picture = Bitmap::new(snip_geometry::Size { w: 64, h: 32 });
                let device = renderer.device();
                let frozen =
                    snip_capture::Frozen::from_pictures(&device, &layout, &[picture]).unwrap();
                let bounds = layout.monitors()[0].bounds;
                let (sender, _receiver) = snip_output::picture_channel();
                app.stage = Stage::Copying(4);
                app.reading = Some(Reading {
                    parts: None,
                    id: 4,
                    coming: Coming::Read(start_read(&frozen, &Region::Rect(bounds)).unwrap()),
                    bounds,
                    drawing: None,
                    output: CaptureOutput::Image,
                    corner_card: true,
                    skip_hidden_scan: true,
                    started: Instant::now(),
                    pin: None,
                    instant: None,
                    ticket: snip_output::ClipTicket::now(),
                    clip: Some(ClipFeed {
                        slot: Arc::default(),
                        handed: Some((
                            Rc::new(RefCell::new(Some(sender))),
                            snip_output::ClipPng::default(),
                        )),
                        answer: None,
                    }),
                });
                app.fail_read = true;
                let result = || copied.then_some(()).ok_or(snip_output::ClipError::Busy);
                if answer_first {
                    app.on_copied(4, result(), Instant::now(), Default::default());
                }
                app.poll_reading(false);
                if !answer_first {
                    app.show_waiting();
                    assert!(app.toasts_said.is_empty(), "not known yet");
                    app.on_copied(4, result(), Instant::now(), Default::default());
                }
                let plain = app.waiting.toast.is_some_and(|t| t.1 == ToastSays::Copied);
                assert_eq!(plain, says.is_none(), "copied, with nothing else to say");
                app.show_waiting();
                let expected: Vec<_> = says.into_iter().collect();
                assert_eq!(
                    app.toasts_said, expected,
                    "{answer_first} {copied} {auto_save}"
                );
                assert!(app.closed.is_empty());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The toast of a capture closed from outside says "saved" only once its file is
    /// written, whichever of the copy and the save answers first.
    #[test]
    fn a_closed_capture_says_saved_only_once_it_is() {
        let dir = app_test_path("closed-save");
        let _ = std::fs::remove_dir_all(&dir);
        for (written, says) in [(true, CLOSED_COPIED_SAVED), (false, CLOSED_COPIED)] {
            for copy_first in [true, false] {
                let mut app = headless_app(&dir);
                let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
                let mut last = LastCapture::new(4, picture, false, true, true);
                last.saving = true;
                app.last = Some(last);
                app.closed.push(closed(4, true));
                app.stage = Stage::Copying(4);
                app.waiting.toast = Some((Rect::default(), ToastSays::CopiedAndSaved));
                let outcome = || match written {
                    true => SaveOutcome::Saved(dir.join("a.png")),
                    false => SaveOutcome::NeedsOtherFolder {
                        kind: SaveFailure::DiskFull,
                        reason: "the disk is full".to_owned(),
                        stage: snip_output::SaveStage::Write,
                        code: None,
                    },
                };
                if !copy_first {
                    app.on_saved(4, outcome());
                }
                app.on_copied(4, Ok(()), Instant::now(), Default::default());
                if copy_first {
                    app.on_saved(4, outcome());
                }
                app.show_waiting();
                assert_eq!(app.toasts_said, [says], "copy first: {copy_first}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One wrong value in the settings file costs only itself, at the start and later, and is
    /// named to the user once.
    #[test]
    fn a_wrong_setting_is_named_once_and_no_other_is_lost() {
        let dir = app_test_path("settings-wrong");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let file = |fps: &str, more: &str| {
            format!(
                "[general]\nfirst_run_done = true\npaused = true\n\
                 [screenshots]\nauto_save = false\n{more}[recording]\nauto_save = false\nfps = {fps}\n"
            )
        };
        std::fs::write(&path, file("50", "")).unwrap();
        let mut app = headless_app(&dir);
        assert!(app.is_paused());
        assert!(!app.settings.screenshots.auto_save && !app.settings.recording.auto_save);
        let said = ["Check settings.toml: recording.fps has a wrong value"];
        assert_eq!(app.toasts_said, said);
        // Read again with the same slip: applied, not said again.
        std::fs::write(&path, file("50", "preview_seconds = 9\n")).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.settings.screenshots.preview_seconds, 9);
        assert_eq!(app.toasts_said, said);
        // A slip in a value in use changes nothing.
        std::fs::write(&path, file("30", "")).unwrap();
        app.on_settings_file_changed();
        std::fs::write(&path, file("\"fast\"", "mode = 1\n")).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.settings.recording.fps, 30);
        assert_eq!(app.toasts_said.len(), 2, "{:?}", app.toasts_said);
        // The first slip once more: said again, in the text kept from the first time.
        std::fs::write(&path, file("50", "")).unwrap();
        app.on_settings_file_changed();
        assert_eq!(app.toasts_said[2], app.toasts_said[0]);
        assert!(std::ptr::eq(app.toasts_said[2], app.toasts_said[0]));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The settings file breaks while Core runs: the last good settings stay and the user
    /// hears of it once, only if it still cannot be read at the second look, and again only
    /// after a good read. A file caught half-written says nothing.
    #[test]
    fn a_settings_file_that_breaks_while_core_runs_is_told_once() {
        let dir = app_test_path("settings-breaks");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let good = "[general]\nfirst_run_done = true\n[recording]\nfps = 30\n";
        let write = |app: &mut App, text: &str| {
            std::fs::write(&path, text).unwrap();
            app.on_settings_file_changed();
        };
        // The second is over: whether a second look was due, and it is taken.
        let second_look = |app: &mut App| {
            // SAFETY: our own window, on this thread; it fails when no such timer is set.
            let due = unsafe { KillTimer(Some(app.hwnd), SETTINGS_TIMER) }.is_ok();
            if due {
                app.on_settings_timer();
                loop {
                    let event = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
                    let looked = matches!(event, Event::SettingsRechecked(_));
                    app.handle_event(event);
                    if looked {
                        break;
                    }
                }
            }
            due
        };
        std::fs::write(&path, good).unwrap();
        let mut app = headless_app(&dir);
        // Its own look at each write, whenever that comes, would set the timer again.
        app.watcher = None;

        // Half-written, whole again before the second is over, or just at the second look.
        write(&mut app, "[general]\nfirst_run_do");
        write(&mut app, good);
        assert!(!second_look(&mut app));
        write(&mut app, "[general]\nfirst_run_do");
        std::fs::write(&path, good).unwrap();
        assert!(second_look(&mut app));
        assert_eq!(app.toasts_said, [""; 0]);

        for spell in 1..=2 {
            write(&mut app, "[recording\nfps = 60\n");
            assert_eq!(app.toasts_said.len(), spell - 1, "not at the first look");
            assert!(second_look(&mut app));
            write(&mut app, "[recording\nfps = 6\n");
            assert!(!second_look(&mut app), "told: nothing more to look for");
            assert_eq!(app.toasts_said, vec![SETTINGS_STAY; spell]);
            assert_eq!(app.settings.recording.fps, 30);
            write(&mut app, good);
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A settings file that cannot be read at the start: nothing is saved by itself, no
    /// Windows setting is changed, the file stays as it is and the user hears of it; once it
    /// can be read, everything in it counts.
    #[test]
    fn a_settings_file_that_cannot_be_read_saves_nothing_and_changes_no_windows_setting() {
        #[derive(Clone, Default)]
        struct Shared(Arc<Mutex<Vec<String>>>);
        impl Store for Shared {
            fn read(&self, _: &str, _: &str) -> Option<String> {
                None
            }
            fn write(&mut self, _: &str, value: &str, _: Option<&str>) {
                self.0.lock().unwrap().push(value.to_owned());
            }
        }
        let dir = app_test_path("settings-broken");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let broken = "[screenshots\nauto_save = false\n";
        std::fs::write(&path, broken).unwrap();
        let store = Shared::default();
        let options = Options::headless(Box::new(store.clone()));
        let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
        let s = &app.settings;
        assert!(!s.screenshots.auto_save && !s.recording.auto_save);
        assert!(!s.recording.game_always_save);
        assert_eq!(s.shortcuts, Settings::default().shortcuts);
        assert!(app.first_run_done && !app.is_paused());
        app.reload_settings();
        assert_eq!(app.toasts_said, [SETTINGS_UNREADABLE]);
        app.settings_writer.flush();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        assert_eq!(*store.0.lock().unwrap(), [""; 0]);

        std::fs::write(
            &path,
            "[general]\nfirst_run_done = true\npaused = true\nstart_at_sign_in = true\n",
        )
        .unwrap();
        app.on_settings_file_changed();
        assert!(app.is_paused() && app.settings.screenshots.auto_save);
        assert!(
            !store.0.lock().unwrap().is_empty(),
            "Windows' settings follow"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The PC locked, disconnected, went to sleep or turned its display off during a delay:
    /// no capture starts when the seconds are over. A monitor change cancels no delay.
    #[test]
    fn leaving_cancels_a_waiting_delay() {
        let dir = app_test_path("delay-left");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        let delayed = || Command::Capture {
            mode: None,
            delay: Some(250),
        };
        for reason in [
            CloseReason::SessionLocked,
            CloseReason::SessionDisconnected,
            CloseReason::Suspending,
            CloseReason::DisplayOff,
        ] {
            app.on_command(delayed());
            assert!(app.delay_pending());
            app.handle_event(Event::CloseOverlay(reason));
            assert!(!app.delay_pending(), "{reason:?}");
            // Its time was up just then.
            app.handle_event(Event::DelayOver(None, app.delay_id));
            assert_eq!(app.captures_started(), 0, "{reason:?}");
        }
        app.on_command(delayed());
        app.handle_event(Event::CloseOverlay(CloseReason::DisplayChanged));
        assert!(app.delay_pending());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A delay cancelled just as its time was up does not start the capture of the next one.
    #[test]
    fn a_cancelled_delay_never_starts_the_next_ones_capture() {
        let dir = app_test_path("delay-next");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        let delayed = |seconds| Command::Capture {
            mode: None,
            delay: Some(seconds),
        };
        app.on_command(delayed(0));
        // Its time is up, and the event waits behind the lock.
        let over = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(over, Event::DelayOver(..)));
        app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
        app.on_command(delayed(250));
        app.handle_event(over);
        assert!(app.delay_pending() && app.captures_started() == 0);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A look at the settings file that comes back after a newer one was applied is dropped,
    /// a failed one too.
    #[test]
    fn an_older_look_at_the_settings_never_undoes_a_newer_one() {
        let dir = app_test_path("settings-order");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let file = |auto_save: &str| {
            format!("[general]\nfirst_run_done = true\n[screenshots]\nauto_save = {auto_save}\n")
        };
        for older in [file("true"), "[screenshots\n".to_owned()] {
            std::fs::write(&path, file("true")).unwrap();
            let mut app = headless_app(&dir);
            std::fs::write(&path, &older).unwrap();
            assert!(app.read_settings_off_thread(Event::SettingsRechecked));
            let late = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
            std::fs::write(&path, file("false")).unwrap();
            app.on_settings_file_changed();
            app.handle_event(late);
            assert!(!app.settings.screenshots.auto_save, "{older}");
            assert!(!app.settings_failing, "{older}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first settings file that can be read counts as one even when it says what Core
    /// already uses: read during a recording, it brings its Windows settings at the end.
    #[test]
    fn the_first_readable_settings_file_counts_after_a_recording_too() {
        use snip_ipc::{MicState, RecState};
        let dir = app_test_path("settings-first-good");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[screenshots\n").unwrap();
        let mut app = headless_app(&dir);
        assert!(app.settings_unreadable);
        app.on_recording_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::On,
        });
        std::fs::write(&path, snip_settings::to_toml(&app.settings)).unwrap();
        app.on_settings_file_changed();
        assert!(app.settings_unreadable, "waits for the recording's end");
        app.on_recording_state(RecState::Discarded);
        app.run_pending();
        assert!(!app.settings_unreadable);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows refuses the lock notices twice, as it may right after a sign-in: Core asks
    /// again until they come. A lock it learns of meanwhile does at once what its notice
    /// would do. Once they come, a lock that Windows no longer confirms is not known any
    /// more, as its unlock may have been missed: what waited shows on Facet's own card.
    #[test]
    fn a_lock_counts_at_once_also_before_its_notices_come() {
        thread_local! {
            static ASKED: Cell<u32> = const { Cell::new(0) };
            static LOCK: Cell<Option<bool>> = const { Cell::new(None) };
        }
        let dir = app_test_path("session-notices");
        let _ = std::fs::remove_dir_all(&dir);
        let mut options = Options::headless(Box::new(Values::default()));
        options.session_locked = || LOCK.get();
        options.session_notices = |_| {
            ASKED.set(ASKED.get() + 1);
            if ASKED.get() < 3 {
                return Err(WinError::new("no session service yet", 1722));
            }
            Ok(())
        };
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        app.run_pending();
        let timer = MSG {
            hwnd: app.hwnd,
            message: WM_TIMER,
            wParam: WPARAM(SESSION_TIMER),
            ..MSG::default()
        };
        assert_eq!(app.locked, None);
        let message = || ClipNotice::Message {
            title: "t",
            line: "l",
        };
        LOCK.set(Some(true));
        app.dispatch_message(&timer);
        assert_eq!((ASKED.get(), app.locked), (2, Some(true)));
        let events: Vec<Event> = app.events.try_iter().collect();
        let locked = CloseReason::SessionLocked;
        assert!(matches!(
            events.as_slice(),
            [Event::CloseOverlay(r), Event::StopRecording(why)]
                if *r == locked && *why == locked.describe()
        ));
        app.show_clip_notice(CLIP_IDS, message(), true);
        assert!(app.clip_card().is_none());
        LOCK.set(None);
        app.dispatch_message(&timer);
        assert_eq!((ASKED.get(), app.locked), (3, None));
        assert!(app.clip_card().is_some());
        LOCK.set(Some(false));
        app.show_clip_notice(CLIP_IDS + 1, message(), true);
        assert_eq!(
            app.locked,
            Some(false),
            "asked again when there is something to show"
        );
        // SAFETY: our own window, on this thread; it fails when no such timer is set.
        let timer_left = unsafe { KillTimer(Some(app.hwnd), SESSION_TIMER) };
        assert!(timer_left.is_err(), "nothing asks again once they come");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows is asked once as its lock notices come, and that answer counts for all: an
    /// unlock and a lock are both seen, also when it says nothing right after.
    #[test]
    fn one_answer_counts_as_the_lock_notices_come() {
        thread_local! {
            static ANSWERS: RefCell<Vec<Option<bool>>> = const { RefCell::new(Vec::new()) };
            static COME: Cell<bool> = const { Cell::new(false) };
        }
        let dir = app_test_path("session-one-answer");
        for (before, answer) in [(Some(true), false), (None, true)] {
            let _ = std::fs::remove_dir_all(&dir);
            COME.set(false);
            let mut options = Options::headless(Box::new(Values::default()));
            options.session_locked = || ANSWERS.with_borrow_mut(|a| a.pop().flatten());
            options.session_notices = |_| {
                if COME.get() {
                    return Ok(());
                }
                Err(WinError::new("no session service yet", 1722))
            };
            let mut app =
                App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
            app.run_pending();
            app.locked = before;
            COME.set(true);
            ANSWERS.set(vec![Some(answer)]);
            app.watch_the_session();
            assert_eq!(app.locked, Some(answer));
            let events: Vec<Event> = app.events.try_iter().collect();
            let told = matches!(
                events.as_slice(),
                [Event::CloseOverlay(_), Event::StopRecording(_)]
            );
            assert_eq!((told, events.is_empty()), (answer, !answer));
            drop(app);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows' message of a lock reaches the notifier while Core still has other work
    /// before it handles the lock.
    #[test]
    fn a_lock_shuts_the_notifier_as_its_message_arrives() {
        struct Gated(Arc<crate::notify::Gate>);
        impl Notifier for Gated {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, _: Notice) {}
            fn withdraw(&mut self, _: u64) {}
            fn gate(&self) -> Option<Arc<crate::notify::Gate>> {
                Some(Arc::clone(&self.0))
            }
        }
        let dir = app_test_path("lock-gate");
        let _ = std::fs::remove_dir_all(&dir);
        let gate = Arc::new(crate::notify::Gate::default());
        let gated = Gated(Arc::clone(&gate));
        let mut options = Options::headless(Box::new(Values::default()));
        options.notifier = Box::new(move |_, _, _, _| Some(Box::new(gated)));
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        assert!(!gate.is_shut());
        let hwnd = app.hwnd;
        let session = |what: u32| {
            // SAFETY: called as Windows calls it for the window, on its thread.
            unsafe { core_proc(hwnd, WM_WTSSESSION_CHANGE, WPARAM(what as usize), LPARAM(0)) };
        };
        session(WTS_SESSION_LOCK);
        assert!(gate.is_shut());
        assert_eq!(app.locked, Some(false), "ahead of Core");
        app.run_pending();
        assert_eq!(app.locked, Some(true));
        session(WTS_SESSION_UNLOCK);
        app.run_pending();
        assert!(!gate.is_shut());
        assert_eq!(app.locked, Some(false));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows signs out while a picture is being saved: WM_ENDSESSION is answered once the
    /// file is there.
    #[test]
    fn the_session_end_waits_for_a_save_under_way() {
        let dir = app_test_path("session-end-save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = headless_app(&dir);
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 900, h: 600 }));
        let last = dir.join("2.png");
        for n in 0..3 {
            let sent = app.send_save(SaveJob {
                capture: 100 + n,
                picture: SavePicture::Encode(Arc::clone(&picture), ImageFormat::Png),
                target: SaveTarget::Exact(Replacement::new(dir.join(format!("{n}.png")))),
                pin: None,
            });
            assert!(sent);
        }
        // SAFETY: called as Windows calls it for the window, on its thread.
        unsafe { core_proc(app.hwnd, WM_ENDSESSION, WPARAM(1), LPARAM(0)) };
        let saved = last.exists();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(saved);
    }

    /// Signing out waits for an Open with change under way, and not for one that is stuck.
    #[test]
    fn the_session_end_waits_a_while_for_an_open_with_change() {
        let dir = app_test_path("session-end-open-with");
        let app = headless_app(&dir);
        let work = CountedWork::open_with();
        assert!(!finish_open_with(Duration::ZERO));
        let ended = Arc::new(AtomicBool::new(false));
        let worker = std::thread::spawn({
            let ended = Arc::clone(&ended);
            move || {
                std::thread::sleep(Duration::from_millis(50));
                ended.store(true, Ordering::Release);
                drop(work);
            }
        });
        // SAFETY: called as Windows calls it for the window, on its thread.
        unsafe { core_proc(app.hwnd, WM_ENDSESSION, WPARAM(1), LPARAM(0)) };
        assert!(ended.load(Ordering::Acquire));
        worker.join().unwrap();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a killed Facet left of a save goes from the screenshots folder after the first
    /// automatic save, not at the start.
    #[test]
    fn the_first_automatic_save_sweeps_what_a_killed_save_left() {
        let dir = app_test_path("save-sweep");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Process ids are multiples of four, so this one is never in use.
        let leftover = dir.join("~Screenshot.png.4294967292-0.facet-tmp");
        let file = std::fs::File::create(&leftover).unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(7 * 60 * 60))
            .unwrap();
        drop(file);
        let mut app = headless_app(&dir);
        assert!(leftover.exists());
        let sent = app.send_save(SaveJob {
            capture: 100,
            picture: SavePicture::Encode(
                Arc::new(Bitmap::new(snip_geometry::Size { w: 8, h: 8 })),
                ImageFormat::Png,
            ),
            target: SaveTarget::Auto {
                folder: dir.clone(),
                name: "Screenshot.png".to_owned(),
            },
            pin: None,
        });
        assert!(sent);
        // The sweep has a thread of its own that nothing waits for.
        let started = Instant::now();
        while leftover.exists() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        let left = leftover.exists();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!left);
    }

    /// Pause and the first run's end are kept for the next start while another value of the
    /// file is wrong, and that value stays as the user wrote it.
    #[test]
    fn pause_is_kept_while_another_setting_is_wrong() {
        let dir = app_test_path("settings-wrong-pause");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[recording]\nfps = 50 # mine\n").unwrap();
        let mut app = headless_app(&dir);
        app.set_paused(true);
        drop(app);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("fps = 50 # mine"), "{text}");
        let app = headless_app(&dir);
        assert!(app.is_paused() && app.settings.general.first_run_done);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program that does not start is reported through the failure callback, from the
    /// thread it was started on, so the editor can still say its folder failed.
    #[test]
    fn a_program_that_cannot_start_is_reported_back() {
        let (tx, rx) = std::sync::mpsc::channel();
        let ui = std::thread::current().id();
        let command = std::process::Command::new("facet-test-no-such-program.exe");
        spawn_off_thread(command, None, move |e| {
            tx.send((e, std::thread::current().id())).unwrap();
        })
        .unwrap();
        let (why, on) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the failure came back");
        assert!(why.starts_with("cannot start Explorer"), "{why}");
        assert_ne!(on, ui, "reported from the spawning thread, not this one");
    }

    /// After Alt+PrtScn, the toast says the window was copied; over a window that hides
    /// itself from screenshots it names it, with the amber "!", instead.
    #[test]
    fn alt_prtscn_over_a_window_hiding_itself_warns_instead_of_copied() {
        assert_eq!(window_copy_says(None), ToastSays::WindowCopied);
        let game = snip_win::HiddenWindow {
            name: "Battlefield\u{2122} 6".to_owned(),
            titled: true,
            pid: 7,
            hides: snip_win::Hides::Excluded,
        };
        let says = window_copy_says(Some(&game));
        assert_eq!(says.kind(), snip_render::ToastKind::Problem);
        assert_eq!(
            says.text(),
            "\u{201C}Battlefield\u{2122} 6\u{201D} hides itself from screenshots, so what\u{2019}s \
             behind it shows instead"
        );
    }

    /// A stand-in for a hook's two switches.
    #[derive(Default)]
    pub(super) struct FakeRouting {
        keys: Cell<bool>,
        escape: Cell<bool>,
    }

    impl RouteKeys for FakeRouting {
        fn set(&self, on: bool) {
            self.keys.set(on);
        }

        fn set_escape_only(&self, on: bool) {
            self.escape.set(on);
        }
    }

    /// The re-review of c56f28a: a hook installed again during a countdown (it starts with
    /// nothing taken) takes Esc only again, and so does one installed after a while with
    /// no hook at all.
    #[test]
    fn a_hook_installed_again_during_a_countdown_takes_esc_only_again() {
        let mut state = RoutingState::default();
        let first = FakeRouting::default();
        assert!(!state.sync(Some(&first), false, true));
        assert!(first.escape.get() && !first.keys.get());
        // `install_keys` replaces the hook.
        state.reset();
        let second = FakeRouting::default();
        state.sync(Some(&second), false, true);
        assert!(second.escape.get());
        // No hook for a while (pause): nothing counts as set until one is there.
        state.reset();
        state.sync(None, false, true);
        let third = FakeRouting::default();
        state.sync(Some(&third), false, true);
        assert!(third.escape.get());
        // The countdown ends.
        state.sync(Some(&third), false, false);
        assert!(!third.escape.get());
    }

    #[test]
    fn the_usual_data_folders_are_recognised() {
        let usual = [PathBuf::from(r"C:\Users\u\AppData\Local\snip")];
        assert!(is_one_of(
            Path::new(r"c:\users\U\AppData\Local\snip\"),
            &usual
        ));
        assert!(!is_one_of(Path::new(r"D:\target\tmp\snip-x"), &usual));
        assert!(!is_one_of(
            Path::new(r"C:\Users\u\AppData\Local\snip2"),
            &usual
        ));
    }

    fn screenshots(preview: bool, preview_errors: bool) -> Screenshots {
        Screenshots {
            preview,
            preview_errors,
            ..Screenshots::default()
        }
    }

    fn monitor(id: u32, left: i32, right: i32, bottom: i32) -> snip_geometry::Monitor {
        snip_geometry::Monitor {
            id: snip_geometry::MonitorId(id),
            bounds: Rect {
                left,
                top: 0,
                right,
                bottom,
            },
            scale_percent: 100,
            hdr: false,
        }
    }

    fn single_monitor_layout() -> (Rect, Layout) {
        let display = monitor(1, 0, 640, 360);
        (display.bounds, Layout::new(vec![display]).unwrap())
    }

    fn two_monitors() -> Layout {
        Layout::new(vec![
            monitor(1, 0, 2560, 1440),
            monitor(2, 2560, 4480, 1080),
        ])
        .unwrap()
    }

    fn blur_doc(rect: snip_geometry::RectF) -> Document {
        let mut d = Document::new(snip_geometry::Size { w: 4000, h: 3000 });
        d.add(snip_draw::Object::Blur(snip_draw::Blur {
            rect,
            look: snip_draw::BlurLook::Blur,
            strength: 5,
        }));
        d
    }

    fn rf(left: f32, top: f32, right: f32, bottom: f32) -> snip_geometry::RectF {
        snip_geometry::RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    fn filled(w: u32, h: u32, px: [u8; 4]) -> Bitmap {
        let mut b = Bitmap::new(snip_geometry::Size { w, h });
        for c in b.bgra.as_chunks_mut::<4>().0 {
            *c = px;
        }
        b
    }

    #[test]
    fn blurs_and_redactions_hide_part_of_the_picture() {
        let hides = |d: &Document| d.objects().any(|(_, o)| hides_part(o));
        assert!(hides(&blur_doc(rf(0.0, 0.0, 10.0, 10.0))));
        let mut d = Document::new(snip_geometry::Size { w: 100, h: 100 });
        d.add(snip_draw::Object::Stroke(snip_draw::Stroke {
            points: vec![snip_geometry::PointF { x: 1.0, y: 1.0 }].into(),
            color: snip_draw::Color::default(),
            width: 4.0,
            highlighter: false,
        }));
        assert!(!hides(&d), "see-through");
        d.add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: rf(0.0, 0.0, 5.0, 5.0),
        }));
        assert!(hides(&d));
    }

    #[test]
    fn a_capture_with_a_drawing_is_read_back_once_and_never_uploaded() {
        // Flattened straight from the frozen textures on the
        // graphics card; the pixels are those of the picture read back and then flattened.
        let r = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 64, 48), monitor(2, 64, 112, 32)]).unwrap();
        // Each pixel different, alpha 0 as a desktop frame may have it.
        let pictures: Vec<Bitmap> = layout
            .monitors()
            .iter()
            .map(|m| {
                let mut b = Bitmap::new(m.bounds.size());
                let w = m.bounds.width();
                for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    *px = [
                        (x * 7 + y * 3) as u8,
                        (y * 5 + x) as u8,
                        m.id.0 as u8 * 90,
                        0,
                    ];
                }
                b
            })
            .collect();
        let frozen = Frozen::from_pictures(&r.device(), &layout, &pictures).unwrap();
        // Across both monitors and the gap below the second.
        let region = Region::Rect(Rect {
            left: 40,
            top: 10,
            right: 90,
            bottom: 44,
        });
        let mut doc = blur_doc(rf(55.0, 14.0, 75.0, 30.0));
        doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: rf(42.0, 36.0, 50.0, 40.0),
        }));
        let before = r.copies();
        let got = flatten_frozen(&r, &frozen, &doc, &region).unwrap();
        let (up, back) = r.copies();
        assert_eq!(
            (up - before.0, back - before.1),
            (0, 1),
            "uploads, read-backs"
        );
        let plain = snip_capture::read_region(&frozen, &region).unwrap();
        let want = flatten(&r, &plain, &doc, Point { x: 40, y: 10 }, &region).unwrap();
        assert!(got.bitmap == want, "the pixels changed");
        assert!(!got.all_black);
    }

    #[test]
    fn a_capture_whose_drawing_cannot_be_painted_in_delivers_nothing() {
        // Never the plain picture, whatever was drawn: it shows what the drawing covered,
        // and would count as a normal copy.
        let plain = filled(8, 8, [1, 2, 3, 255]);
        let failed = Err(WinError::new("render: flatten", -1));
        assert!(matches!(
            drawing_outcome(failed, plain.clone()),
            DrawingOutcome::Withhold { .. }
        ));
        // Flattened, it goes out.
        let flat = filled(8, 8, [9, 9, 9, 255]);
        match drawing_outcome(Ok(flat.clone()), plain) {
            DrawingOutcome::Deliver(b) => assert_eq!(b.bgra, flat.bgra),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_withheld_capture_s_card_covers_what_the_drawing_hides() {
        // The picture starts at 100,200 on the virtual desktop; the blur covers its pixels
        // 2..5 across and 1..3 down (rounded outwards).
        let plain = filled(8, 6, [10, 20, 30, 255]);
        // A blur covers its feather band too (strength 5: 8 pixels round its box), so the
        // whole of this small picture; a pixelation only its box.
        let card = masked(
            plain.clone(),
            &blur_doc(rf(102.5, 201.0, 104.2, 202.5)),
            Point { x: 100, y: 200 },
        );
        assert!(
            card.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px != [10, 20, 30, 255])
        );
        // A pen line too, over the same pixels.
        for object in [
            snip_draw::Object::Blur(snip_draw::Blur {
                rect: rf(102.5, 201.0, 104.2, 202.5),
                look: snip_draw::BlurLook::Pixelate,
                strength: 5,
            }),
            snip_draw::Object::Stroke(snip_draw::Stroke {
                points: vec![
                    snip_geometry::PointF { x: 103.0, y: 202.0 },
                    snip_geometry::PointF { x: 104.0, y: 202.0 },
                ]
                .into(),
                color: snip_draw::Color {
                    a: 255,
                    ..snip_draw::Color::default()
                },
                width: 1.8,
                highlighter: false,
            }),
        ] {
            let mut d = Document::new(snip_geometry::Size { w: 4000, h: 3000 });
            d.add(object);
            let card = masked(plain.clone(), &d, Point { x: 100, y: 200 });
            for y in 0..6 {
                for x in 0..8 {
                    let covered = (2..5).contains(&x) && (1..3).contains(&y);
                    let px = card.pixel(x, y).unwrap();
                    assert_eq!(px != [10, 20, 30, 255], covered, "at {x},{y}: {px:?}");
                    if covered {
                        assert_eq!(px[3], 255, "opaque");
                    }
                }
            }
        }
    }

    #[test]
    fn unsaved_edits_hold_the_end_of_the_session_back_until_none_is_left() {
        let mut b = EndBlock::default();
        // Nothing unsaved: the session ends, nothing to take back.
        assert_eq!(b.query(0, 0), EndAnswer::Allow);
        assert!(!b.settle(0));
        // Unsaved edits: held back, the reason set once.
        assert_eq!(b.query(2, 0), EndAnswer::Block { set_reason: true });
        assert_eq!(b.query(2, 0), EndAnswer::Block { set_reason: false });
        assert!(!b.settle(1));
        // The last one saved or discarded: the reason goes, once.
        assert!(b.settle(0));
        assert!(!b.settle(0));
        assert_eq!(b.query(1, 0), EndAnswer::Block { set_reason: true });
    }

    #[test]
    fn a_forced_end_of_the_session_is_not_held_back() {
        let mut b = EndBlock::default();
        assert_eq!(b.query(1, ENDSESSION_CRITICAL), EndAnswer::Allow);
        // Sign-out (ENDSESSION_LOGOFF) is held back like a shutdown.
        assert_eq!(
            b.query(1, 0x8000_0000_u32 as i32 as isize),
            EndAnswer::Block { set_reason: true }
        );
    }

    fn prt_scn(text: &str) -> Shortcut {
        text.parse().unwrap()
    }

    #[test]
    fn prt_scn_takes_the_whole_screen_at_once() {
        let layout = two_monitors();
        let all = layout.virtual_bounds();
        assert_eq!(
            instant_region(Start::Instant(InstantRequest::new(None, 1)), &layout, None),
            Some(all)
        );
        assert_eq!(
            all,
            Rect {
                left: 0,
                top: 0,
                right: 4480,
                bottom: 1440
            }
        );
    }

    #[test]
    fn alt_prt_scn_instant_region_cuts_window_frame_to_screens() {
        let layout = two_monitors();
        // Window spanning both monitors, overhanging top edge.
        let frame = Rect {
            left: 1600,
            top: -40,
            right: 2400,
            bottom: 900,
        };
        assert_eq!(
            instant_region(
                Start::Instant(InstantRequest::new(Some(1), 1)),
                &layout,
                Some(frame)
            ),
            Some(Rect {
                left: 1600,
                top: 0,
                right: 2400,
                bottom: 900,
            })
        );
        // Window wholly outside monitors returns None.
        let off = Rect {
            left: 5000,
            top: 0,
            right: 5400,
            bottom: 300,
        };
        assert_eq!(
            instant_region(
                Start::Instant(InstantRequest::new(Some(1), 1)),
                &layout,
                Some(off)
            ),
            None
        );
        assert_eq!(
            instant_region(
                Start::Instant(InstantRequest::new(Some(1), 1)),
                &layout,
                None
            ),
            None
        );
    }

    #[test]
    fn alt_prt_scn_never_uses_a_stale_frame() {
        let old = Rect {
            left: 10,
            top: 20,
            right: 310,
            bottom: 220,
        };
        let moved = Rect {
            left: -500,
            top: 20,
            right: -50,
            bottom: 320,
        };
        for (samples, expected, count) in [
            (vec![Some(old), None], None, 1),
            (vec![Some(old), Some(moved), Some(moved)], Some(moved), 2),
            (vec![Some(old), Some(moved), Some(old)], None, 2),
            (vec![Some(old), Some(old)], Some(old), 1),
        ] {
            let mut frames = samples.into_iter();
            let mut freezes = 0;
            let result = freeze_window(
                42,
                |hwnd| {
                    assert_eq!(hwnd, 42);
                    frames.next().unwrap()
                },
                |area| {
                    freezes += 1;
                    Ok(area)
                },
            )
            .unwrap();
            assert_eq!(result, expected);
            assert_eq!(freezes, count);
        }
    }

    #[test]
    fn only_a_session_that_can_take_a_screenshot_freezes_the_pointer() {
        let off = Screenshots::default();
        let mut on = Screenshots {
            pointer: true,
            ..Screenshots::default()
        };
        for start in [
            Start::Instant(InstantRequest::new(None, 1)),
            Start::Instant(InstantRequest::new(Some(1), 1)),
            Start::Overlay(None),
            Start::Overlay(Some(ModeName::Rectangle)),
            Start::Overlay(Some(ModeName::Window)),
            Start::Overlay(Some(ModeName::FullScreen)),
            Start::Overlay(Some(ModeName::Freeform)),
            Start::Record(None),
        ] {
            assert!(!screenshot_pointer(start, &off));
            assert!(screenshot_pointer(start, &on));
        }
        assert!(!screenshot_pointer(Start::TextExtractor, &on));
        assert!(!screenshot_pointer(Start::ColorPicker, &on));
        on.unified_overlay = true;
        assert!(!screenshot_pointer(Start::Record(None), &on));
        assert!(screenshot_pointer(Start::Overlay(None), &on));
    }

    #[test]
    fn overlay_keys_always_open_the_overlay() {
        let layout = two_monitors();
        for start in [
            Start::Overlay(None),
            Start::Overlay(Some(ModeName::Window)),
            Start::TextExtractor,
            Start::ColorPicker,
            Start::Record(None),
        ] {
            assert_eq!(instant_region(start, &layout, None), None);
        }
    }

    fn check(
        state: snip_win::NotificationState,
        covers: bool,
        hidden: bool,
        clipped: bool,
    ) -> FullScreenCheck {
        FullScreenCheck {
            state,
            covers_monitor: covers,
            pointer_hidden: hidden,
            pointer_clipped: clipped,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: Some(Rect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            }),
        }
    }

    #[test]
    fn a_prefix_check_has_to_be_fresh_and_about_the_same_window() {
        let start = Instant::now();
        let checked = |foreground| PrefixCheck {
            started: start,
            foreground: 31,
            screen: FullScreenCheck {
                foreground,
                ..no_full_screen()
            },
        };
        let latest = start + Duration::from_millis(100);
        assert_eq!(
            checked(Some(31)).reuse(latest, || 31),
            Some(checked(Some(31)).screen)
        );
        assert!(checked(Some(31)).reuse(latest, || 32).is_none());
        for other in [None, Some(0), Some(32)] {
            assert!(checked(other).reuse(start, || 31).is_none());
        }
        let warmed = start + Duration::from_millis(125);
        assert!(checked(Some(31)).reuse(warmed, || 31).is_none());
    }

    #[test]
    fn unverifiable_zero_foreground_full_screen_check_is_treated_as_no_game() {
        use snip_win::NotificationState::{Busy, RunningD3dFullScreen};
        for state in [Busy, RunningD3dFullScreen] {
            for fg in [None, Some(0)] {
                let c = FullScreenCheck {
                    foreground: fg,
                    ..check(state, true, false, false)
                };
                assert!(
                    !c.is_full_screen_app(),
                    "state={state:?} fg={fg:?} must not count as full-screen app without verified HWND"
                );
                assert!(
                    !c.is_full_screen_game(),
                    "state={state:?} fg={fg:?} must not count as full-screen game without verified HWND"
                );
                assert_eq!(
                    overlay_activation(&c),
                    Activation::Focused,
                    "state={state:?} fg={fg:?} must fall back to ordinary desktop Focused activation"
                );
            }
        }
    }

    #[test]
    fn locked_pointer_in_fullscreen_game_takes_focus_to_allow_selection() {
        use snip_win::NotificationState::{Busy, RunningD3dFullScreen};
        for state in [Busy, RunningD3dFullScreen] {
            let covers = state == Busy;
            for (hidden, clipped, expected) in [
                // Free pointer, as in the Battlefield 6 menu (log of 2026-11-22).
                (false, false, Activation::Unfocused),
                // Clipped (Roblox), hidden (War Thunder), or both need focus to release the lock.
                (false, true, Activation::Focused),
                (true, false, Activation::Focused),
                (true, true, Activation::Focused),
            ] {
                assert_eq!(
                    overlay_activation(&check(state, covers, hidden, clipped)),
                    expected,
                    "state={state:?} hidden={hidden} clipped={clipped}"
                );
            }
        }
    }

    #[test]
    fn everything_else_gets_the_usual_focused_overlay() {
        use snip_win::NotificationState::{AcceptsNotifications, Busy, PresentationMode};
        // A maximised window (the taskbar's strip is left) or the desktop.
        for (state, covers) in [
            (Busy, false),
            (AcceptsNotifications, true),
            (PresentationMode, true),
        ] {
            for hidden in [false, true] {
                for clipped in [false, true] {
                    assert_eq!(
                        overlay_activation(&check(state, covers, hidden, clipped)),
                        Activation::Focused,
                        "state={state:?} hidden={hidden} clipped={clipped}"
                    );
                }
            }
        }
    }

    #[test]
    fn zones_stay_off_only_the_game_window_an_unfocused_overlay_opens_over() {
        use snip_win::NotificationState::{AcceptsNotifications, Busy};
        let game = check(Busy, true, false, false);
        assert_eq!(
            zone_game_window(Some(&game), overlay_activation(&game)),
            Some(0x1234)
        );
        // Focused (a locked pointer), a browser in F11, the desktop: no window kept off.
        assert_eq!(zone_game_window(Some(&game), Activation::Focused), None);
        let f11 = FullScreenCheck {
            non_game_app: true,
            ..game
        };
        assert_eq!(zone_game_window(Some(&f11), Activation::Unfocused), None);
        let desktop = check(AcceptsNotifications, false, false, false);
        assert_eq!(
            zone_game_window(Some(&desktop), Activation::Unfocused),
            None
        );
        assert_eq!(zone_game_window(None, Activation::Unfocused), None);
    }

    #[test]
    fn a_cancelled_prefix_just_before_the_idle_timer_restarts_the_delay_on_release() {
        use idle_trim::Timer;
        let mut trim = IdleTrim::default();
        let mut paint = PrefixWarm::default();
        let mut prefix = Warm::default();
        let at = Instant::now();
        paint.on_turn(true, || at);
        paint.on_turn(false, || at);
        assert_eq!(trim.on_turn(false), Timer::Set);
        // Hold the prefix across the original deadline. A completed trim would
        // reset the paint cooldown, so it must not have fired yet here.
        let next = at + idle_trim::DELAY - Duration::from_secs(1);
        assert!(!paint.on_prefix(next), "the previous paint is still warm");
        assert!(prefix.on_held(true, next, || Some(Some(()))));
        assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), Timer::Kill);
        assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), Timer::Keep);
        let released = next + Duration::from_millis(1500);
        assert!(prefix.release(released).is_some());
        assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), Timer::Set);
        assert!(trim.on_timer(false));
        assert_eq!(trim.on_turn(false), Timer::Keep);
    }

    #[test]
    fn closing_pins_after_an_idle_trim_arms_one_more_idle_period() {
        use idle_trim::Timer;

        let dir = scratch_dir("pin-trim");
        let mut app = headless_app(&dir);
        app.idle_trim = IdleTrim::default();
        assert_eq!(app.idle_trim.on_turn(false), Timer::Set);
        app.idle_trim.timer_set(1);
        assert!(app.idle_trim.on_timer(false));

        app.on_pin_event(PinEvent::HoverLeave(PinId(1)));
        assert_eq!(app.idle_trim.on_turn(false), Timer::Keep);
        app.on_pin_event(PinEvent::Closed(PinId(1)));
        assert!(!app.idle_trim.still_idle(false));
        assert_eq!(app.idle_trim.on_turn(false), Timer::Set);
        app.idle_trim.timer_set(2);
        // A second close restarts the delay, even on an otherwise idle turn.
        app.on_pin_event(PinEvent::Closed(PinId(2)));
        assert_eq!(app.idle_trim.on_turn(false), Timer::Set);
        assert_eq!(app.idle_trim.on_turn(false), Timer::Keep);
        assert!(app.idle_trim.on_timer(false));
        assert_eq!(app.idle_trim.on_turn(false), Timer::Keep);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pending_trim_waits_for_real_prefix_sessions_but_not_for_a_keyboard_boost() {
        use idle_trim::Timer;
        for sessions in [Some(()), None] {
            let mut trim = IdleTrim::default();
            let mut prefix = Warm::default();
            let now = Instant::now();
            assert_eq!(trim.on_turn(false), Timer::Set);
            assert!(prefix.on_held(true, now, || Some(sessions)));
            assert_eq!(
                trim.on_timer(graphics_in_use(false, &prefix)),
                sessions.is_none()
            );
            assert!(prefix.on_tick(now + warm::LIFE).is_some());
            let next = if sessions.is_some() {
                Timer::Set
            } else {
                Timer::Keep
            };
            assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), next);
            assert!(graphics_in_use(true, &prefix));
        }
    }

    #[test]
    fn warm_duplication_is_skipped_over_full_screen_app() {
        assert!(!should_warm_duplication(true));
        assert!(should_warm_duplication(false));
    }

    #[test]
    fn the_prefix_prepares_the_current_capture_choices_after_an_unrelated_session() {
        // Recording, standalone extraction and colour picking report no capture choices.
        let mut saved = Screenshots {
            mode: ModeName::Window,
            quick_markup: true,
            ..Screenshots::default()
        };
        let prefix = Start::Overlay(None);
        let recent = Some((Mode::FullScreen, false));
        assert_eq!(
            capture_choices(prefix, recent, &saved),
            (Mode::FullScreen, false)
        );
        assert_eq!(capture_choices(prefix, None, &saved), (Mode::Window, true));
        // Applying a change in Settings clears the remembered pair.
        saved.mode = ModeName::Freeform;
        saved.quick_markup = false;
        assert_eq!(
            capture_choices(prefix, None, &saved),
            (Mode::Freeform, false)
        );
        let named = Start::Overlay(Some(ModeName::Rectangle));
        assert_eq!(
            capture_choices(named, Some((Mode::Window, true)), &saved),
            (Mode::Rectangle, true)
        );
    }

    #[test]
    fn prefix_warm_over_full_screen_app_is_gated_by_switch() {
        assert!(should_prefix_warm(true, false, false));
        assert!(!should_prefix_warm(true, true, false));
        assert!(should_prefix_warm(true, true, true));
        assert!(!should_prefix_warm(false, true, true));
    }

    #[test]
    fn overlay_game_detection_is_independent_of_recording_game_mode() {
        use snip_win::NotificationState::{AcceptsNotifications, Busy, RunningD3dFullScreen};
        use std::cell::Cell;

        let game = check(Busy, true, false, false);
        assert_eq!(
            overlay_quiet_game_recording(Some(&game), false),
            None,
            "recording game_mode=false suppresses quiet-game recording"
        );
        assert_eq!(
            overlay_full_screen_game(Some(&game)),
            Some(game.monitor),
            "overlay game detection stays active even with recording game_mode=false"
        );
        let d3d = check(RunningD3dFullScreen, true, true, true);
        assert_eq!(overlay_full_screen_game(Some(&d3d)), Some(d3d.monitor));
        let f11_browser = FullScreenCheck {
            non_game_app: true,
            ..check(Busy, true, false, false)
        };
        assert_eq!(overlay_full_screen_game(Some(&f11_browser)), None);
        assert_eq!(overlay_full_screen_game(None), None);

        // Exercise the REAL `App::capture` caller: with `[recording] game_mode = false`,
        // `App::capture` must still wire `overlay.set_full_screen_game(Some(Some(bounds)))`
        // while keeping `full_screen_app` (quiet-game recording) `None`, and on a desktop open
        // `App::capture` must pass `set_full_screen_open_check` so `State::show` makes zero
        // duplicate `full_screen_check` calls.
        const GAME_HWND: isize = 0x5101;
        const DESKTOP_HWND: isize = 0x5102;
        thread_local! {
            static CAPTURE_IS_GAME: Cell<bool> = const { Cell::new(true) };
            static CAPTURE_GAME_HWND: Cell<isize> = const { Cell::new(GAME_HWND) };
            static OVERLAY_FG: Cell<isize> = const { Cell::new(0) };
            static OVERLAY_FS_CALLS: Cell<usize> = const { Cell::new(0) };
            static VIDEO_LAUNCH_CALLS: Cell<usize> = const { Cell::new(0) };
        }
        let (bounds, layout) = single_monitor_layout();
        let dir = scratch_dir("game-mode-off");
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n[screenshots]\nmode = \"rectangle\"\nrectangle_zones = \"off\"\n[recording]\ngame_mode = false\n",
        )
        .unwrap();
        let fake_layout = layout.clone();
        let options = Options {
            freeze: Box::new(move |device, _live_layout, _warm, _defer_clean| {
                let mut grey = Bitmap::new(bounds.size());
                grey.bgra.fill(0x80);
                Frozen::from_pictures(device, &fake_layout, &[grey])
            }),
            video: Box::new(|_| {
                VIDEO_LAUNCH_CALLS.set(VIDEO_LAUNCH_CALLS.get() + 1);
                Err(WinError::new("facet-video: none in this test", 1))
            }),
            full_screen_check: || {
                if CAPTURE_IS_GAME.get() {
                    FullScreenCheck {
                        state: Busy,
                        covers_monitor: true,
                        pointer_hidden: false,
                        pointer_clipped: false,
                        non_game_app: false,
                        foreground: Some(CAPTURE_GAME_HWND.get() as u64),
                        monitor: Some(Rect {
                            left: 0,
                            top: 0,
                            right: 640,
                            bottom: 360,
                        }),
                    }
                } else {
                    FullScreenCheck {
                        state: AcceptsNotifications,
                        covers_monitor: false,
                        pointer_hidden: false,
                        pointer_clipped: false,
                        non_game_app: false,
                        foreground: Some(DESKTOP_HWND as u64),
                        monitor: None,
                    }
                }
            },
            ..overlay_options()
        };
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.ignore_system_closes = true;
        {
            let overlay = app.overlay.as_mut().unwrap();
            overlay.hide_for_tests();
            overlay.set_foreground_hooks_for_tests(|| OVERLAY_FG.get(), |_| true);
            overlay.set_full_screen_check_for_tests(|| {
                OVERLAY_FS_CALLS.set(OVERLAY_FS_CALLS.get() + 1);
                None
            });
        }

        // 1. Real `App::capture` over a game with `recording.game_mode = false`:
        CAPTURE_IS_GAME.set(true);
        OVERLAY_FG.set(GAME_HWND);
        OVERLAY_FS_CALLS.set(0);
        app.capture(Start::Overlay(Some(ModeName::Rectangle)));
        {
            let overlay = app.overlay.as_mut().unwrap();
            assert!(overlay.is_open(), "App::capture must open the overlay");
            assert_eq!(
                overlay.full_screen_game_for_tests(),
                Some(Some(bounds)),
                "App::capture must wire full_screen_game even when recording.game_mode=false"
            );
            assert_eq!(
                overlay.full_screen_app_for_tests(),
                None,
                "App::capture must suppress quiet-game recording when recording.game_mode=false"
            );
            overlay.close_for_tests();
        }

        // 2. Real `App::capture` on desktop: `State::show` must reuse App's pre-freeze check
        //    (0 duplicate full_screen_check calls).
        app.prefix_warm.on_prefix(Instant::now());
        CAPTURE_IS_GAME.set(false);
        OVERLAY_FG.set(DESKTOP_HWND);
        OVERLAY_FS_CALLS.set(0);
        app.capture(Start::Overlay(Some(ModeName::Rectangle)));
        {
            let overlay = app.overlay.as_mut().unwrap();
            assert!(
                overlay.is_open(),
                "desktop App::capture must open the overlay"
            );
            assert_eq!(
                overlay.full_screen_game_for_tests(),
                None,
                "desktop open must clear full_screen_game"
            );
            assert_eq!(
                OVERLAY_FS_CALLS.get(),
                0,
                "desktop App::capture must pass its pre-freeze check to State::show with 0 duplicate checks"
            );
            overlay.close_for_tests();
        }

        // 3. Principle 6: Win+Shift+R instant quiet game recording checks live foreground at
        //    commit time and cancels if foreground moved to null (0), another app, or Facet
        //    itself, while still committing when the verified game still owns foreground.
        app.settings.recording.enabled = true;
        app.settings.recording.game_mode = true;
        CAPTURE_IS_GAME.set(true);
        CAPTURE_GAME_HWND.set(GAME_HWND);
        VIDEO_LAUNCH_CALLS.set(0);
        for moved_fg in [0isize, DESKTOP_HWND] {
            OVERLAY_FG.set(moved_fg);
            app.capture(Start::Record(None));
            assert_eq!(
                VIDEO_LAUNCH_CALLS.get(),
                0,
                "Win+Shift+R quiet game recording must not launch video when live foreground is {moved_fg:#x}"
            );
            assert!(
                !app.recorder.active(),
                "Win+Shift+R quiet game recording must not start when live foreground is {moved_fg:#x}"
            );
            assert!(
                !app.overlay.as_ref().unwrap().is_open(),
                "failed quiet game recording commit must fail closed without opening overlay"
            );
        }
        // If full_screen_check reported one of Facet's own windows as foreground, fail closed.
        let own_hwnd = app.overlay.as_ref().unwrap().windows_for(&layout)[0].0;
        CAPTURE_GAME_HWND.set(own_hwnd);
        OVERLAY_FG.set(own_hwnd);
        app.capture(Start::Record(None));
        assert_eq!(
            VIDEO_LAUNCH_CALLS.get(),
            0,
            "Win+Shift+R quiet game recording must never launch when checked HWND belongs to Facet"
        );
        // Positive control: when live foreground matches the verified non-Facet game HWND,
        // quiet game recording attempts to launch video immediately.
        CAPTURE_GAME_HWND.set(GAME_HWND);
        OVERLAY_FG.set(GAME_HWND);
        app.capture(Start::Record(None));
        assert_eq!(
            VIDEO_LAUNCH_CALLS.get(),
            1,
            "Win+Shift+R quiet game recording must reach recorder launch when live foreground still matches verified game"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn instant_game_record_monitor_requires_game_mode() {
        use snip_win::NotificationState::{Busy, RunningD3dFullScreen};
        let locked = check(RunningD3dFullScreen, true, true, true);
        let record = |c: &FullScreenCheck| {
            instant_game_record_target(Start::Record(None), Some(c), false, true, true)
        };
        // A D3D lobby (Valorant) and a covering RTS / MOBA both qualify with a free pointer.
        let busy_rts = check(Busy, true, false, false);
        for game in [
            locked,
            check(RunningD3dFullScreen, true, false, false),
            busy_rts,
        ] {
            let expected = game.verified_foreground().zip(game.monitor);
            assert!(expected.is_some(), "missing game target for {game:?}");
            assert_eq!(record(&game), expected, "{game:?}");
        }
        let null_fg = FullScreenCheck {
            foreground: None,
            ..locked
        };
        let f11_browser = FullScreenCheck {
            non_game_app: true,
            ..busy_rts
        };
        for other in [null_fg, f11_browser, check(Busy, false, false, false)] {
            assert_eq!(record(&other), None, "{other:?}");
        }
        for (start, active, offered, game_mode) in [
            (Start::Record(None), false, true, false),
            (Start::Overlay(None), false, true, true),
            (Start::Record(None), true, true, true),
            (Start::Record(None), false, false, true),
        ] {
            assert_eq!(
                instant_game_record_target(start, Some(&locked), active, offered, game_mode),
                None,
                "{start:?} active={active} offered={offered} game_mode={game_mode}"
            );
        }
    }

    #[test]
    fn plain_prt_scn_opens_the_overlay_by_default_and_full_screen_behind_its_switch() {
        let (hooked, registered) =
            key_bindings(&snip_settings::Shortcuts::default(), true, false, true);
        assert!(hooked.contains(&(prt_scn("PrtScn"), Trigger::Screenshot)));
        assert!(hooked.contains(&("Win+Shift+S".parse().unwrap(), Trigger::Screenshot)));
        assert!(hooked.iter().all(|(_, t)| *t != Trigger::FullScreenNow));
        // Plain PrtScn goes to the hook, never to a registered hotkey.
        assert!(
            registered
                .iter()
                .all(|(k, _)| k.key != snip_settings::Key::PrintScreen)
        );
        let s = snip_settings::Shortcuts {
            print_screen_full_screen: true,
            ..snip_settings::Shortcuts::default()
        };
        let (hooked, _) = key_bindings(&s, true, false, true);
        assert!(hooked.contains(&(prt_scn("PrtScn"), Trigger::FullScreenNow)));
        assert_eq!(
            hooked
                .iter()
                .filter(|(_, t)| *t == Trigger::FullScreenNow)
                .count(),
            1
        );
    }

    fn alt_print_screen(extra: &str, recording: bool) -> snip_win::Decision {
        use snip_win::{KeyEvent, KeyMachine};

        // As written by 0.8.0, before there was a take_window_key setting.
        let file = format!("[shortcuts]\n{extra} = \"Alt+PrtScn\"\n");
        let settings = snip_settings::parse(&file).unwrap();
        let (hooked, _) = key_bindings(&settings.shortcuts, true, recording, true);
        let mut keys = KeyMachine::new(hooked);
        let press = |vk| KeyEvent {
            vk,
            down: true,
            injected_by_us: false,
        };
        keys.on_event(press(0xA4)); // Left Alt
        keys.on_event(press(0x2C)) // PrtScn
    }

    #[test]
    fn existing_extra_shortcuts_keep_alt_print_screen_after_upgrade() {
        use snip_win::Decision::SwallowAndTrigger;

        assert_eq!(
            [
                alt_print_screen("extra_screenshot", true),
                alt_print_screen("extra_record", true),
                alt_print_screen("extra_record", false),
            ],
            [
                SwallowAndTrigger(Trigger::Screenshot),
                SwallowAndTrigger(Trigger::Record),
                SwallowAndTrigger(Trigger::WindowNow),
            ]
        );
    }

    #[test]
    fn prt_scn_switch_off_binds_no_plain_prt_scn_and_window_key_is_independent() {
        let s = snip_settings::Shortcuts {
            take_print_screen: false,
            ..snip_settings::Shortcuts::default()
        };
        let (hooked, registered) = key_bindings(&s, true, false, true);
        assert!(
            !hooked.iter().any(|(k, _)| *k == prt_scn("PrtScn")),
            "plain PrtScn left to Windows"
        );
        assert!(
            hooked.contains(&(prt_scn("Alt+PrtScn"), Trigger::WindowNow)),
            "Alt+PrtScn stays on by default independently of plain PrtScn"
        );
        assert!(
            registered
                .iter()
                .all(|(k, _)| k.key != snip_settings::Key::PrintScreen)
        );

        let both_off = snip_settings::Shortcuts {
            take_print_screen: false,
            take_window_key: false,
            ..snip_settings::Shortcuts::default()
        };
        let (hooked, registered) = key_bindings(&both_off, true, false, true);
        assert!(
            hooked
                .iter()
                .chain(&registered)
                .all(|(k, _)| k.key != snip_settings::Key::PrintScreen)
        );

        let window_off = snip_settings::Shortcuts {
            take_window_key: false,
            ..snip_settings::Shortcuts::default()
        };
        let (hooked, _) = key_bindings(&window_off, true, false, true);
        assert!(hooked.contains(&(prt_scn("PrtScn"), Trigger::Screenshot)));
        assert!(hooked.iter().all(|(_, t)| *t != Trigger::WindowNow));
    }

    #[test]
    fn win_shift_t_is_taken_only_with_text_recognition_and_its_switch_on() {
        let win_shift_t: Shortcut = "Win+Shift+T".parse().unwrap();
        let bound = |s: &snip_settings::Shortcuts, text| {
            let (hooked, registered) = key_bindings(s, text, false, true);
            let all = hooked.into_iter().chain(registered);
            all.filter(|(_, t)| *t == Trigger::TextExtractor)
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        let on = snip_settings::Shortcuts::default();
        assert_eq!(bound(&on, true), [win_shift_t]);
        // `[text] enabled = false`: the key is left to Windows and other programs.
        assert_eq!(bound(&on, false), []);
        let off = snip_settings::Shortcuts {
            take_text_key: false,
            ..snip_settings::Shortcuts::default()
        };
        assert_eq!(bound(&off, true), []);
        // It goes to the hook, as Win+Shift+S does.
        let (hooked, _) = key_bindings(&on, true, false, true);
        assert!(hooked.contains(&(win_shift_t, Trigger::TextExtractor)));
    }

    #[test]
    fn win_shift_c_goes_to_the_hook_only_with_its_switch_on() {
        let win_shift_c: Shortcut = "Win+Shift+C".parse().unwrap();
        let bound = |s: &snip_settings::Shortcuts| {
            let (hooked, registered) = key_bindings(s, false, false, true);
            assert!(registered.iter().all(|(_, t)| *t != Trigger::ColorPicker));
            hooked
                .into_iter()
                .filter(|(_, t)| *t == Trigger::ColorPicker)
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        // On by default, also with text recognition off.
        assert_eq!(bound(&snip_settings::Shortcuts::default()), [win_shift_c]);
        let off = snip_settings::Shortcuts {
            take_picker_key: false,
            ..snip_settings::Shortcuts::default()
        };
        assert_eq!(bound(&off), []);
    }

    /// Pin from clipboard's key goes to the hook only once it is set, with its switch on
    /// and Pin to screen on; never as a registered hotkey.
    #[test]
    fn the_pin_clipboard_key_goes_to_the_hook_only_when_set_and_on() {
        let key: Shortcut = "Ctrl+Alt+V".parse().unwrap();
        let bound = |s: &snip_settings::Shortcuts, pins: bool| {
            let (hooked, registered) = key_bindings(s, true, false, pins);
            assert!(registered.iter().all(|(_, t)| *t != Trigger::PinClipboard));
            hooked
                .into_iter()
                .filter(|(_, t)| *t == Trigger::PinClipboard)
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        // No key and the switch off by default.
        assert_eq!(bound(&snip_settings::Shortcuts::default(), true), []);
        let on = snip_settings::Shortcuts {
            pin_clipboard: Some(key),
            take_pin_clipboard_key: true,
            ..snip_settings::Shortcuts::default()
        };
        assert_eq!(bound(&on, true), [key]);
        assert_eq!(bound(&on, false), [], "Pin to screen off");
        let switch_off = snip_settings::Shortcuts {
            take_pin_clipboard_key: false,
            ..on
        };
        assert_eq!(bound(&switch_off, true), []);
        let no_key = snip_settings::Shortcuts {
            pin_clipboard: None,
            ..on
        };
        assert_eq!(bound(&no_key, true), []);
    }

    /// A clipboard picture larger than the graphics card's largest bitmap is scaled down to
    /// fit it, keeping its shape; one that fits stays as it is.
    #[test]
    fn a_clipboard_picture_too_large_for_a_bitmap_is_scaled_down() {
        let size = |w, h| snip_geometry::Size { w, h };
        let long = fit_bitmap_side(Bitmap::new(size(32_768, 4)));
        assert_eq!(long.size, size(16_384, 2));
        let fits = fit_bitmap_side(Bitmap::new(size(16_384, 3)));
        assert_eq!(fits.size, size(16_384, 3));
    }

    #[test]
    fn a_rounded_short_side_does_not_leave_a_pin_over_the_limit() {
        let size = |w, h| snip_geometry::Size { w, h };
        let tall = Bitmap::new(size(32, 16_385));
        let wide = Bitmap::new(size(16_385, 32));
        assert_eq!(fit_bitmap_side_of(&tall).size, size(32, 16_384));
        assert_eq!(fit_bitmap_side(wide).size, size(16_384, 32));
    }

    #[test]
    fn editing_a_pin_preserves_the_scan_background_of_the_original_editor() {
        let dir = scratch_dir("pin-artwork");
        let mut app = headless_app(&dir);
        app.renderer = Some(Rc::new(
            Renderer::new(snip_render::Backend::Software).unwrap(),
        ));
        app.pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        app.settings.screenshots.pins = true;
        app.settings.screenshots.copied_toast = false;
        app.settings.screenshots.auto_copy_edits = false;
        let mut picture = filled(160, 48, [0; 4]);
        picture.bgra[..4].fill(255);
        for artwork in [true, false] {
            let picture = Arc::new(picture.clone());
            if artwork {
                app.open_picture_while((picture, EditorSource::Artwork, None), &|| true)
                    .unwrap();
            } else {
                app.open_editor(picture, None, None).unwrap();
            }
            app.pin_from_editor(0);
            app.editors.clear();
            let id = app.pins.ids().pop().unwrap();
            app.pin_request(id, PinRequest::Edit);
            while app.editors.is_empty() {
                let event = app.events.recv_timeout(Duration::from_secs(5)).unwrap();
                app.handle_event(event);
            }
            let editor = app.editors.pop().unwrap();
            let source = editor.pin_source().unwrap();
            let job = snip_ocr::Job {
                token: 1,
                picture: source.picture,
                crop: None,
                opened_picture: source.opened_picture,
                qr: false,
            };
            let scan = job.part().unwrap();
            assert_eq!(scan.bgra[0], 255);
            assert_eq!(scan.bgra[4], if artwork { 0 } else { 255 });
        }
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An editor's picture too tall for a pin's layer is pinned
    /// scaled down the same way, read from the editor's copy without taking it.
    #[test]
    fn an_editor_picture_too_tall_for_a_pin_is_scaled_down_from_its_copy() {
        let size = |w, h| snip_geometry::Size { w, h };
        let tall = Bitmap::new(size(1280, 30_000));
        let fitted = fit_bitmap_side_of(&tall);
        assert_eq!(fitted.size.h, 16_384);
        assert_eq!(
            fitted.size.w,
            (1280.0 * 16_384.0 / 30_000.0f64).round() as u32
        );
        assert_eq!(
            fit_bitmap_side_of(&Bitmap::new(size(40, 30))).size,
            size(40, 30)
        );
    }

    /// A flattening of a very tall picture (ten bands) on its way for a pin, in a headless
    /// Core, with the time it began by the test's clock.
    fn app_with_tall_pin(dir: &Path) -> (App, Instant) {
        let size = snip_geometry::Size { w: 16, h: 40_960 };
        let picture = Bitmap::new(size);
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let image = renderer.image(&picture).unwrap();
        let mut doc = Document::new(size);
        doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: snip_geometry::RectF {
                left: 2.0,
                top: 100.0,
                right: 12.0,
                bottom: 200.0,
            },
        }));
        let whole = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 16,
            bottom: 40_960,
        });
        let at = Point { x: 0, y: 0 };
        let work =
            snip_render::start_flatten_image(&renderer, &picture, &image, &doc, at, &whole, None)
                .unwrap();
        let mut app = headless_app(dir);
        let pin = PinWork::new(PinFlat::Png(PinId(1)), work);
        let start = pin.since;
        app.pin_flattens.push(pin);
        (app, start)
    }

    /// A very tall picture on a slow card, each band 900 ms after the one before: longer in
    /// all than [`READ_LIMIT`], but the card is working, so Core's thread is never held for
    /// the bands still to come. (A look that does not wait takes the two bands already
    /// painted at most.)
    #[test]
    fn a_slow_card_s_bands_never_hold_core_for_the_rest_of_a_tall_pin() {
        let dir = app_test_path("tall-pin-slow");
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, mut now) = app_with_tall_pin(&dir);
        let mut before = 0;
        let mut looks = 0;
        while let Some(pin) = app.pin_flattens.first() {
            let arrived = pin.work.arrived();
            assert!(arrived <= before + 2, "from {before} to {arrived} bands");
            if arrived != before {
                now += Duration::from_millis(900);
                before = arrived;
            }
            looks += 1;
            assert!(looks < 60_000, "never came");
            std::thread::sleep(Duration::from_micros(500));
            app.poll_pin_flattens_at(now);
        }
        assert!(before >= 8, "the picture came after band {before} of 10");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A card that stops half-way is given up [`READ_LIMIT`] after the last band it gave, not
    /// sooner and not later.
    #[test]
    fn a_card_that_hangs_half_way_through_a_tall_pin_is_given_up_after_the_limit() {
        let dir = app_test_path("tall-pin-hangs");
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, start) = app_with_tall_pin(&dir);
        let last = start + Duration::from_millis(900);
        for _ in 0..60_000 {
            if app.pin_flattens[0].work.arrived() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
            app.poll_pin_flattens_at(last);
        }
        assert!(app.pin_flattens[0].work.arrived() > 0, "no band came");
        app.pin_flattens[0].work.hang_for_tests();
        app.poll_pin_flattens_at(last);
        app.poll_pin_flattens_at(last + READ_LIMIT - Duration::from_millis(1));
        assert_eq!(app.pin_flattens.len(), 1, "given up too soon");
        // The band given last may still be on the copy thread, which is not the card's fault.
        for _ in 0..60_000 {
            app.poll_pin_flattens_at(last + READ_LIMIT);
            if app.pin_flattens.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert!(app.pin_flattens.is_empty(), "never given up");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A picture too tall for one pin whose flattening fails is not pinned, and the editor it
    /// was asked in says so in its toast. Headless, with a hidden editor.
    #[test]
    fn a_tall_pin_that_cannot_be_painted_says_so_in_its_editor() {
        let dir = app_test_path("tall-pin-fails");
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, _) = app_with_tall_pin(&dir);
        let editor = hidden_editor(false);
        let mut pin = app.pin_flattens.pop().unwrap();
        pin.what = PinFlat::Large {
            editor: PinEditor {
                name: None,
                hwnd: editor.hwnd(),
                opened_picture: false,
            },
            centre: Point { x: 0, y: 0 },
        };
        let last = pin.since;
        app.editors.push(editor);
        app.pin_flattens.push(pin);
        app.pin_flattens[0].work.hang_for_tests();
        for _ in 0..60_000 {
            app.poll_pin_flattens_at(last + READ_LIMIT * 2);
            if app.pin_flattens.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        assert!(app.pin_flattens.is_empty(), "never given up");
        assert_eq!(app.pin_count(), 0);
        assert_eq!(
            app.editors[0].toast().as_deref(),
            Some("Couldn\u{2019}t pin that image")
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Hide words under pen lines" reaches an open editor at once, a recording or not; the
    /// other settings wait for the recording's end.
    #[test]
    fn the_pen_lines_switch_reaches_editors_during_a_recording() {
        use snip_ipc::{MicState, RecState};
        let dir = app_test_path("pen-hides-recording");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        let editor = Editor::open_with(
            Arc::new(Bitmap::new(snip_geometry::Size { w: 200, h: 100 })),
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        app.editors.push(editor);
        let mut new = app.settings().clone();
        new.text.pen_hides_words = false;
        assert!(!app.apply(new.clone()).deferred);
        assert!(!app.editors[0].pen_hides());
        app.on_recording_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::On,
        });
        new.text.pen_hides_words = true;
        assert!(!app.apply(new.clone()).deferred, "nothing else changed");
        assert!(app.editors[0].pen_hides() && app.settings().text.pen_hides_words);
        new.text.pen_hides_words = false;
        new.screenshots.preview_seconds += 1;
        assert!(app.apply(new.clone()).deferred);
        assert!(!app.editors[0].pen_hides());
        assert_ne!(app.settings(), &new);
        app.on_recording_state(RecState::Discarded);
        app.run_pending();
        assert_eq!(app.settings(), &new);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pins turned off while a large pin was being made: its editor says it was not pinned.
    #[test]
    fn a_large_pin_made_after_pins_were_turned_off_says_so() {
        let dir = app_test_path("large-pin-off");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        app.settings.screenshots.pins = false;
        let picture = Bitmap::new(snip_geometry::Size { w: 200, h: 100 });
        let options = EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        };
        let editor = Editor::open_with(Arc::new(picture.clone()), None, options).unwrap();
        let hwnd = editor.hwnd();
        app.editors.push(editor);
        app.on_large_editor_pin(
            PinEditor {
                name: None,
                hwnd,
                opened_picture: false,
            },
            picture,
            Point { x: 0, y: 0 },
        );
        assert_eq!(app.pin_count(), 0);
        assert_eq!(
            app.editors[0].toast().as_deref(),
            Some("Couldn\u{2019}t pin that image")
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clipboard picture is pinned centred on the work area at 100 %, or zoomed out to
    /// fit 80 % of it.
    #[test]
    fn a_clipboard_picture_is_centred_and_fits_the_work_area() {
        let work = Rect {
            left: 1920,
            top: 0,
            right: 1920 + 2000,
            bottom: 1000,
        };
        let size = |w, h| snip_geometry::Size { w, h };
        assert_eq!(
            clipboard_pin_place(size(400, 200), work, 100),
            (
                Point {
                    x: 1920 + 800,
                    y: 400
                },
                1.0
            )
        );
        // 2400 x 400 must fit 1600 wide: two thirds, 1600 x 267, centred.
        let (at, zoom) = clipboard_pin_place(size(2400, 400), work, 100);
        assert!((zoom - 2.0 / 3.0).abs() < 1e-6, "{zoom}");
        assert_eq!(
            at,
            Point {
                x: 1920 + 200,
                y: 366
            }
        );
        // 1000 x 1000 must fit 800 high.
        let (_, zoom) = clipboard_pin_place(size(1000, 1000), work, 100);
        assert!((zoom - 0.8).abs() < 1e-6, "{zoom}");
        // 4000 x 40 is too thin to zoom out at all: 100 %, wider than the work area.
        let (at, zoom) = clipboard_pin_place(size(4000, 40), work, 100);
        assert_eq!(
            (at, zoom),
            (
                Point {
                    x: 1920 - 1000,
                    y: 480
                },
                1.0
            )
        );
    }

    /// Pin from clipboard: nothing while Pin to screen is off; no picture on the
    /// clipboard gives the note toast. Headless: no clipboard is read here.
    #[test]
    fn pin_from_clipboard_needs_pins_on_and_notes_no_picture() {
        let dir = app_test_path("pin-paste");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), "").unwrap();
        let mut app = headless_app(&dir);
        app.on_clipboard_picture(None);
        assert_eq!(app.toasts_said, [snip_render::TOAST_TEXT_NO_PICTURE]);
        app.toasts_said.clear();
        app.settings.screenshots.pins = false;
        assert!(!app.pin_clipboard());
        app.on_clipboard_picture(None);
        assert!(app.toasts_said.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_extra_key_on_prt_scn_goes_to_the_hook_too() {
        let s = snip_settings::Shortcuts {
            extra_screenshot: Some(prt_scn("Ctrl+PrtScn")),
            extra_record: Some("Ctrl+Alt+F10".parse().unwrap()),
            ..snip_settings::Shortcuts::default()
        };
        let (hooked, _) = key_bindings(&s, true, false, true);
        assert!(hooked.contains(&(prt_scn("Ctrl+PrtScn"), Trigger::Screenshot)));
        let extra_screenshot = snip_settings::Shortcuts {
            extra_screenshot: Some("Ctrl+Alt+F9".parse().unwrap()),
            ..snip_settings::Shortcuts::default()
        };
        assert_eq!(
            key_bindings(&extra_screenshot, true, false, true).1,
            [("Ctrl+Alt+F9".parse().unwrap(), Trigger::Screenshot)]
        );
    }

    /// The recording keys follow the recording switch. With recording on,
    /// Win+Shift+R (taken by default) goes to the hook and an extra recording key is
    /// registered; with `[recording] enabled = false` neither is bound, so Windows' own
    /// Win+Shift+R works and no failed shortcut names the hidden recording rows.
    #[test]
    fn the_record_keys_follow_the_recording_switch() {
        let s = snip_settings::Shortcuts {
            extra_record: Some("Ctrl+Alt+F10".parse().unwrap()),
            ..snip_settings::Shortcuts::default()
        };
        assert!(s.take_record_key, "the default takes it");
        let win_shift_r: Shortcut = "Win+Shift+R".parse().unwrap();
        let records = |b: &Bindings| {
            b.iter()
                .filter(|(_, t)| *t == Trigger::Record)
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
        };
        let (hooked, registered) = key_bindings(&s, true, true, true);
        assert_eq!(records(&hooked), [win_shift_r]);
        assert_eq!(records(&registered), ["Ctrl+Alt+F10".parse().unwrap()]);
        let (hooked, registered) = key_bindings(&s, true, false, true);
        assert_eq!(records(&hooked), []);
        assert_eq!(records(&registered), []);
        // Its own switch off: Win+Shift+R stays Windows' with recording on too.
        let off = snip_settings::Shortcuts {
            take_record_key: false,
            ..snip_settings::Shortcuts::default()
        };
        assert_eq!(records(&key_bindings(&off, true, true, true).0), []);
    }

    /// Only a path. Each test decides if Core starts with a missing or populated folder.
    fn app_test_path(tag: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-{tag}-{}", std::process::id()))
    }

    fn headless_app(dir: &Path) -> App {
        let options = Options::headless(Box::new(Values::default()));
        App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap()
    }

    #[test]
    fn an_editor_with_no_save_pending_can_wait_for_a_folder() {
        let dir = scratch_dir("editor-wait");
        let mut app = headless_app(&dir);
        app.editors.push(hidden_editor(true));
        assert_eq!(SAVES.with(|s| s.wait(Duration::ZERO)), 0);
        app.mailbox.watch.start_for_test();
        app.dispatch_message(&MSG {
            hwnd: HWND(app.editors[0].hwnd() as *mut _),
            ..MSG::default()
        });
        let watch = &app.mailbox.watch;
        assert!(!watch.would_restart_after(60));
        assert!(watch.would_restart_after(120));
        app.watch_work(Work::IDLE);
        assert!(!watch.would_restart_after(300));
        watch.requested();
        assert!(!watch.would_restart_after(60));
        assert!(watch.would_restart_after(120));
        for work in [Work::DRAIN, Work::FRAME, Work::REQUEST] {
            app.watch_work(work);
            assert!(!watch.would_restart_after(60));
            assert!(watch.would_restart_after(120));
        }
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stuck_capture_clears_quickly_unless_it_would_cost_a_picture() {
        let dir = scratch_dir("capture-wait");
        let mut app = app_with_hidden_overlay(&dir);
        let watch = app.mailbox.watch.clone();
        watch.start_for_test();
        let overlay = app.overlay.as_mut().unwrap();
        let (bounds, layout) = single_monitor_layout();
        let frozen = Frozen::from_pictures(
            &overlay.device().unwrap(),
            &layout,
            &[Bitmap::new(bounds.size())],
        )
        .unwrap();
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                Activation::Unfocused,
            )
            .unwrap();
        app.watch_work(Work::IDLE);
        assert!(watch.would_restart_after(15));

        app.editors.push(hidden_editor(false));
        app.watch_work(Work::IDLE);
        assert!(!watch.would_restart_after(60), "untitled");
        app.editors[0].file_saved(dir.join("saved.png"));
        app.watch_work(Work::IDLE);
        assert!(watch.would_restart_after(15), "saved");
        app.editors[0].mark_modified_for_tests();
        app.watch_work(Work::IDLE);
        assert!(!watch.would_restart_after(60), "edited");
        assert!(watch.would_restart_after(120));

        app.editors.clear();
        app.pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        app.pins
            .pin_bitmap(
                &app.overlay.as_ref().unwrap().renderer(),
                &filled(100, 100, [0; 4]),
                Point { x: 0, y: 0 },
            )
            .unwrap();
        app.watch_work(Work::IDLE);
        assert!(!watch.would_restart_after(60), "pin");
        assert!(watch.would_restart_after(120));
        app.overlay.as_mut().unwrap().close_for_tests();
        app.watch_work(Work::IDLE);
        assert!(
            !watch.would_restart_after(300),
            "a pin alone needs no timer"
        );
        app.watch_work(Work::MESSAGE);
        assert!(!watch.would_restart_after(60));
        assert!(watch.would_restart_after(120));
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn update_waits_until_an_open_leaves_the_queue_even_on_failure() {
        let dir = scratch_dir("update-open");
        let mut app = headless_app(&dir);
        let next_call = |app: &App| loop {
            if let Event::Call(job) = app.events.recv_timeout(Duration::from_secs(5)).unwrap() {
                break job;
            }
        };
        assert!(!app.has_unsaved_picture());
        app.open_picture_command(dir.join("missing.png"));
        assert!(app.has_unsaved_picture(), "cold open accepted");
        let failed = next_call(&app);
        assert!(app.has_unsaved_picture(), "completion still queued");
        assert!(
            finish_saves_for_session_end(Duration::ZERO),
            "no file to write"
        );
        failed(&mut app);
        assert!(!app.has_unsaved_picture());

        let (entered, decoding) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let handle = app.handle();
        let end = Instant::now() + Duration::from_secs(5);
        let worker = std::thread::spawn(move || {
            crate::open_picture::serve_open_with(&handle, None, end, || {
                entered.send(()).unwrap();
                wait.recv().unwrap();
                Ok((Arc::new(filled(4, 4, [255; 4])), EditorSource::Paste, None))
            })
        });
        next_call(&app)(&mut app);
        decoding.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(app.has_unsaved_picture(), "worker decoding");
        resume.send(()).unwrap();
        let waiting = next_call(&app);
        assert!(app.has_unsaved_picture(), "worker waiting for the editor");
        assert!(finish_saves_for_session_end(Duration::ZERO));
        drop(waiting);
        assert!(matches!(
            worker.join().unwrap(),
            snip_ipc::Reply::Refused { .. }
        ));
        assert!(!app.has_unsaved_picture());
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn update_waits_for_pin_decode_and_fit_even_after_the_source_closes() {
        let dir = scratch_dir("update-pin");
        let mut app = headless_app(&dir);
        let png = Arc::new(snip_output::encode_png(&filled(5, 3, [255; 4])));
        app.edit_pin(PinId(1), png, Rect::default());
        app.fit_large_pin(
            PinEditor {
                name: None,
                hwnd: 0,
                opened_picture: true,
            },
            Point { x: 0, y: 0 },
            LargePin::Flat(Bitmap::new(snip_geometry::Size { w: 16_385, h: 2 })),
        );
        // Neither the pin nor the source editor is around to block an update.
        let mut queued = Vec::new();
        while queued.len() < 2 {
            if let Event::Call(job) = app.events.recv_timeout(Duration::from_secs(5)).unwrap() {
                queued.push(job);
            }
        }
        assert!(app.has_unsaved_picture());
        assert!(finish_saves_for_session_end(Duration::ZERO));
        drop(queued.pop());
        assert!(app.has_unsaved_picture());
        drop(queued);
        assert!(!app.has_unsaved_picture());
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn update_waits_through_capture_readback_and_saves() {
        let dir = update_test_dir("picture");
        let mut app = headless_app(&dir);
        assert!(!app.has_unsaved_picture());
        app.delay_pending.store(true, Ordering::Release);
        assert!(app.has_unsaved_picture());
        app.delay_pending.store(false, Ordering::Release);
        for stage in [Stage::Reading(1), Stage::Copying(1)] {
            app.stage = stage;
            assert!(app.has_unsaved_picture());
        }
        app.stage = Stage::Answered(1, true);
        let save = CountedWork::save();
        assert!(app.has_unsaved_picture());
        drop(save);
        assert!(!app.has_unsaved_picture());
    }

    fn update_test_dir(tag: &str) -> PathBuf {
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("tmp")
            .join(format!("update-{tag}-{}", std::process::id()))
    }

    /// A dialog such as Save As holds the window's thread for longer than the updater waits
    /// for an answer.
    #[test]
    fn update_keeps_waiting_while_a_dialog_is_open() {
        let dir = update_test_dir("dialog");
        let app = headless_app(&dir);
        let ask = snip_ipc::Request::PrepareUpdate {
            quit: false,
            sent: snip_ipc::update::counter(),
        };
        assert_eq!(
            crate::ipc_server::answer(&app.handle(), ask),
            snip_ipc::Reply::Refused {
                reason: snip_ipc::update::UNSAVED.to_owned()
            }
        );
    }

    #[test]
    fn update_released_after_the_client_gave_up_cannot_quit() {
        let dir = update_test_dir("timeout");
        let mut app = headless_app(&dir);
        let handle = app.handle();
        let pipe = snip_ipc::session_pipe_name(Some(&dir)).unwrap();
        let _server = snip_ipc::Server::listen_with_client::<snip_ipc::CoreProtocol>(
            &pipe,
            move |r, peer| crate::ipc_server::answer_client(&handle, r, peer),
        )
        .unwrap();
        let client = std::thread::spawn(move || {
            snip_ipc::send(
                &pipe,
                &snip_ipc::Request::PrepareUpdate {
                    quit: true,
                    sent: snip_ipc::update::counter(),
                },
                2000,
            )
        });
        let job = loop {
            if let Event::Call(f) = app.events.recv_timeout(Duration::from_secs(3)).unwrap() {
                break f;
            }
        };
        assert!(matches!(
            client.join().unwrap(),
            Err(snip_ipc::IpcError::Timeout) | Ok(snip_ipc::Reply::Refused { .. })
        ));
        job(&mut app);
        assert!(!app.quit_requested());
    }

    /// The window tests supply their own pictures and stand-ins for system services.
    fn overlay_options() -> Options {
        Options {
            keys: false,
            windows: true,
            store: Box::new(Values::default()),
            system_changes: false,
            freeze: Box::new(|_, _, _, _| Err(CaptureError::Unsupported)),
            tray: Box::new(|_, _| Err(WinError::new("tray: none in this test", 1))),
            ran_before: false,
            first_run_page: false,
            ui: Box::new(|_| Ok(())),
            notifier: no_notifier(),
            video: Box::new(|_| Err(WinError::new("facet-video: none in this test", 1))),
            core_pipe: String::new(),
            reveal: Box::new(|_| {}),
            copy_file: Box::new(|_, done| done(Ok(()))),
            display_hold: Box::new(|_| {}),
            full_screen_check: no_full_screen,
            session_locked: || Some(false),
            session_notices: snip_win::register_session_notices,
        }
    }

    fn app_with_hidden_overlay(dir: &Path) -> App {
        let mut app = headless_app(dir);
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        let mut overlay = Overlay::prepare(&layout).unwrap();
        overlay.hide_for_tests();
        app.overlay = Some(overlay);
        app
    }

    #[test]
    fn a_prefix_without_an_overlay_returns_its_boost() {
        let dir = app_test_path("prefix-boost");
        let mut app = app_with_hidden_overlay(&dir);
        // Stand in for Win+Shift without asking for the desktop's picture. Each
        // trigger consumes the prefix, so the hook sends no release afterwards.
        app.settings.screenshots.pins = false;
        app.settings.recording.enabled = false;
        for action in [
            "pin", "record", "busy", "pause", "display", "release", "expiry",
        ] {
            assert!(app.overlay.as_mut().unwrap().boost_ahead());
            let start = Instant::now() - warm::LIFE;
            assert!(app.warm.on_held(true, start, || Some(None)));
            match action {
                "pin" => app.on_trigger(Trigger::PinClipboard),
                "record" => app.on_trigger(Trigger::Record),
                "busy" => {
                    app.delay_pending.store(true, Ordering::Release);
                    app.on_trigger(Trigger::Screenshot);
                    app.delay_pending.store(false, Ordering::Release);
                }
                "pause" => app.on_command(Command::Pause),
                "display" => app.handle_event(Event::CloseOverlay(CloseReason::DisplayChanged)),
                "expiry" => app.on_warm_timer(),
                _ => app.on_prefix(false),
            }
            assert!(app.warm.deadline().is_none(), "{action}");
            assert!(
                !app.overlay.as_mut().unwrap().drop_boost_ahead(),
                "{action}"
            );
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_spare_pin_window_waits_until_pins_are_enabled() {
        let dir = app_test_path("pin-spare");
        let mut app = app_with_hidden_overlay(&dir);
        app.settings.screenshots.pins = false;
        app.prepare_transients();
        assert!(app.pins.wants_spare(), "deferred at startup");
        app.serve_pins();
        assert!(app.pins.wants_spare(), "still off");
        app.settings.screenshots.pins = true;
        app.serve_pins();
        assert!(!app.pins.wants_spare(), "ready for the first pin");
        app.settings.screenshots.pins = false;
        app.serve_pins();
        assert!(app.pins.wants_spare(), "released while off");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_disabled_copy_toast_is_never_painted_ahead() {
        let dir = app_test_path("stage-toast");
        let mut app = app_with_hidden_overlay(&dir);
        app.stage = Stage::Copying(1);
        app.waiting.timing = Some(Delivery {
            capture: 1,
            confirmed: Instant::now(),
            read_ms: None,
            copy_ms: None,
            toast: None,
            toast_steps: None,
            card: None,
            over_fade: false,
        });
        app.waiting.toast = Some((monitor(1, 0, 800, 600).bounds, ToastSays::CopiedAndSaved));
        app.settings.screenshots.copied_toast = false;
        app.stage_toast();
        assert!(app.waiting.staged.is_none());
        // The switch can change while the clipboard thread is still working.
        app.settings.screenshots.copied_toast = true;
        app.stage_toast();
        assert!(app.waiting.staged.is_some());
        let mut last = capture(true);
        last.saving = true;
        app.last = Some(last);
        app.on_saved(1, SaveOutcome::Saved("early.png".into()));
        let (area, says) = app.waiting.toast.unwrap();
        assert_eq!(says, ToastSays::CopiedAndSaved);
        assert!(app.take_staged_toast(area, says).is_some());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The toast first, then the card on a later turn; nothing while the overlay is open or
    /// paints its exit (`overlay_busy`), nor while the copy has not answered (`held`). The
    /// exit fade itself is not busy (`Overlay::exit_needs_frames` is false): they show over it.
    #[test]
    fn the_toast_shows_first_then_the_card_on_a_later_turn() {
        for (toast, card, held, busy, want) in [
            (true, true, false, false, Some(Show::Toast)),
            (false, true, false, false, Some(Show::Card)),
            (false, false, false, false, None),
            (true, true, false, true, None),
            (false, true, false, true, None),
            (true, true, true, false, None),
            (false, true, true, false, None),
        ] {
            assert_eq!(
                next_show(toast, card, held, busy),
                want,
                "toast {toast}, card {card}, held {held}, busy {busy}"
            );
        }
    }

    /// A Windows notification is handed to its thread in the toast's turn, not a turn (a
    /// frame, while the toast animates) later; the corner card still waits for its own turn.
    /// Headless: no toast window, the notifier a fake that records what it was handed.
    #[test]
    fn a_windows_notification_goes_in_the_toasts_turn_and_a_card_waits() {
        #[derive(Clone, Default)]
        struct Handed(Rc<RefCell<Vec<u64>>>);
        impl Notifier for Handed {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, notice: Notice) {
                self.0.borrow_mut().push(notice.capture);
            }
            fn withdraw(&mut self, _: u64) {}
        }
        for (card_setting, handed_in_toast_turn) in [("windows", true), ("card", false)] {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!(
                    "snip-core-notify-turn-{card_setting}-{}",
                    std::process::id()
                ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("settings.toml"),
                format!("[screenshots]\nnotification = \"{card_setting}\"\n"),
            )
            .unwrap();
            let handed = Handed::default();
            let mut options = Options::headless(Box::new(Values::default()));
            let fake = handed.clone();
            options.notifier = Box::new(move |_, _, _, _| Some(Box::new(fake)));
            let mut app =
                App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
            let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 4, h: 4 }));
            app.last = Some(LastCapture::new(7, picture, false, false, true));
            app.waiting.toast = Some((Rect::default(), ToastSays::Copied));
            app.waiting.card = true;
            app.show_waiting();
            assert!(
                app.waiting.toast.is_none(),
                "{card_setting}: the toast's turn"
            );
            assert_eq!(
                (handed.0.borrow().clone(), app.waiting.card),
                if handed_in_toast_turn {
                    (vec![7], false)
                } else {
                    (vec![], true)
                },
                "{card_setting}: after the toast's turn"
            );
            // The next turn shows the card (or has nothing left to do).
            app.show_waiting();
            assert!(!app.waiting.card, "{card_setting}: after the next turn");
            assert_eq!(handed.0.borrow().len(), usize::from(handed_in_toast_turn));
            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_capture_goes_from_reading_to_copying_to_answered() {
        // The toast and card wait while either the readback or its copy is pending.
        assert!(!Stage::Idle.holds_windows());
        let reading = Stage::Reading(7);
        assert!(reading.holds_windows());
        let copying = reading.read(7);
        assert_eq!(copying, Stage::Copying(7));
        assert!(copying.holds_windows());

        // Either answer releases the windows. A duplicate answer is ignored.
        let copied = copying.answer(7, true).unwrap();
        assert_eq!(copied, Stage::Answered(7, true));
        assert!(!copied.holds_windows());
        assert_eq!(copied.answer(7, true), None);
        let failed = copying.answer(7, false).unwrap();
        assert_eq!(failed, Stage::Answered(7, false));
        assert!(!failed.holds_windows());
        // A picture arriving after the clipboard block leaves its answer as it is.
        assert_eq!(failed.read(7), failed);
        assert_eq!(copying.read(7), Stage::Copying(7));
    }

    #[test]
    fn a_picture_reply_cannot_return_focus_for_a_newer_text_or_colour_copy() {
        let mut returns = Vec::new();
        for copied in [true, false] {
            let mut waiting = Waiting {
                picture_attempt: Some(11),
                ..Waiting::default()
            };
            // Picture 7 came from attempt 11. The next tool has confirmed
            // during its exit fade, but its own clipboard answer is pending.
            let mut stage = Stage::Copying(7);
            let text = TextNotice {
                capture: 12,
                at: Rect::default(),
                success: None,
            };
            let mut due = true;
            assert!(waiting.answer_picture(&mut stage, 7, copied, Some(12), || {
                if std::mem::take(&mut due) {
                    returns.push((copied, 11));
                }
            }));
            assert_eq!(stage, Stage::Answered(7, copied));
            if text.finish(12, !copied, &mut waiting) && std::mem::take(&mut due) {
                returns.push((copied, 12));
            }
            assert!(!due);
        }
        assert_eq!(returns, [(true, 12), (false, 12)]);
    }

    #[test]
    fn a_picture_reply_hands_back_once_during_its_own_fade() {
        for copied in [true, false] {
            let waiting = Waiting {
                picture_attempt: Some(11),
                ..Waiting::default()
            };
            let mut stage = Stage::Copying(7);
            let mut count = 0;
            assert!(waiting.answer_picture(&mut stage, 7, copied, Some(11), || count += 1));
            assert!(!waiting.answer_picture(&mut stage, 7, copied, Some(11), || count += 1));
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn text_copy_toasts_and_hands_back_only_for_its_own_capture() {
        let mut waiting = Waiting::default();
        let at = Rect {
            left: 10,
            top: 20,
            right: 12,
            bottom: 22,
        };
        let text = TextNotice {
            capture: 5,
            at,
            success: Some(ToastSays::TextCopied),
        };
        let quiet = TextNotice {
            success: None,
            ..text
        };
        assert!(quiet.finish(5, true, &mut waiting));
        assert!(waiting.toast.is_none());
        assert!(quiet.finish(5, false, &mut waiting));
        assert_eq!(waiting.toast, Some((at, copy_failed_toast())));
        assert!(!text.finish(6, true, &mut waiting));
        assert_eq!(waiting.toast, Some((at, copy_failed_toast())));
        assert!(text.finish(5, true, &mut waiting));
        assert_eq!(waiting.toast, Some((at, ToastSays::TextCopied)));
        assert!(!text.finish(6, false, &mut waiting));
        assert_eq!(waiting.toast, Some((at, ToastSays::TextCopied)));
    }

    #[test]
    fn a_read_back_failing_after_the_clipboard_had_the_block_still_takes_its_answer() {
        // The block is on the clipboard: its answer, before or after the failure, counts
        // (the sound plays as for any copy).
        assert_eq!(Stage::Copying(7).read_failed(true), Stage::Copying(7));
        assert_eq!(
            Stage::Copying(7).read_failed(true).answer(7, true),
            Some(Stage::Answered(7, true))
        );
        assert_eq!(
            Stage::Answered(7, true).read_failed(true),
            Stage::Answered(7, true)
        );
        // Nothing went to the clipboard: the capture is over.
        assert_eq!(Stage::Reading(7).read_failed(false), Stage::Idle);
    }

    #[test]
    fn rejected_notification_omits_the_arguments() {
        let raw = "private-sentinel";
        assert!(parse_launch(raw).is_none());
        let events = crate::logging::events(|| log_rejected_notification(raw));
        assert!(events.contains("notification: a click") && !events.contains(raw));
    }

    #[test]
    fn an_earlier_captures_answer_or_picture_changes_nothing() {
        // Capture 8 was confirmed while capture 7's copy was still with the clipboard.
        assert_eq!(Stage::Reading(8).answer(7, true), None);
        assert_eq!(Stage::Copying(8).answer(7, false), None);
        assert_eq!(Stage::Reading(8).read(7), Stage::Reading(8));
        // A readback that failed left nothing waiting.
        assert_eq!(Stage::Idle.read(7), Stage::Idle);
        assert_eq!(Stage::Idle.answer(7, true), None);
    }

    #[test]
    fn the_sound_and_the_toast_come_only_for_a_copy_that_worked_with_their_switch_on() {
        // Each switch turns off its own only.
        let on = Screenshots::default();
        let sound_off = Screenshots {
            sound: false,
            ..Screenshots::default()
        };
        let toast_off = Screenshots {
            copied_toast: false,
            ..Screenshots::default()
        };
        type Wanted = fn(CopyEnd, &Screenshots) -> bool;
        let cases: [(Wanted, Screenshots); 2] =
            [(sound_wanted, sound_off), (toast_wanted, toast_off)];
        for (wanted, off) in cases {
            assert!(wanted(CopyEnd::Copied, &on));
            assert!(!wanted(CopyEnd::Copied, &off));
            for ended in [CopyEnd::Failed, CopyEnd::Newer] {
                assert!(!wanted(ended, &on));
                assert!(!wanted(ended, &off));
            }
        }
    }

    #[test]
    fn a_failed_copy_shows_the_card_with_its_note() {
        let s = Screenshots::default();
        let mut last = capture(false);
        last.copy = CopyEnd::Failed;
        assert!(matches!(last.note(), PreviewNote::CopyFailed));
        assert!(preview_wanted(&last.note(), &s));
    }

    #[test]
    fn spotlight_geometry_follows_the_card_and_the_compressed_notification() {
        let mut last = capture(false);
        let parts = crate::overlay_window::Parts::sample();
        last.parts = Some(parts.clone());
        let mut kept = last.kept();
        let from = editor_from_card(&last);
        drop(last);
        kept.let_go();
        assert!(Arc::ptr_eq(&parts, from.parts.as_ref().unwrap()));
        assert!(Arc::ptr_eq(&parts, kept.parts.as_ref().unwrap()));
    }

    /// The last capture as `on_read` makes it, auto-saved or not.
    fn capture(auto_save: bool) -> LastCapture {
        LastCapture::new(
            1,
            Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
            false,
            auto_save,
            true,
        )
    }

    // Saving rules. The overlay delivers a capture
    // on release with Quick markup off and on Copy with it on (an Esc delivers nothing), so
    // these rules make the file at capture time and at copy time, with the drawing in it.

    #[test]
    fn save_as_asks_where_and_auto_saves_nothing_besides() {
        let looked = std::cell::Cell::new(false);
        let folder = || {
            looked.set(true);
            Ok(PathBuf::from(r"D:\shots"))
        };
        assert_eq!(file_plan(true, true, folder), FilePlan::AskWhere);
        assert_eq!(file_plan(true, false, folder), FilePlan::AskWhere);
        assert!(!looked.get(), "Save As chooses its own destination");

        assert_eq!(file_plan(false, false, folder), FilePlan::Nothing);
        assert!(!looked.get(), "auto-save is off");
        assert_eq!(
            file_plan(false, true, folder),
            FilePlan::AutoInto(PathBuf::from(r"D:\shots"))
        );
        assert!(looked.get());
    }

    #[test]
    fn an_unknown_folder_makes_the_card_say_the_save_failed() {
        let plan = file_plan(false, true, || Err("no Screenshots folder".to_owned()));
        assert_eq!(plan, FilePlan::Cannot("no Screenshots folder".to_owned()));
        let mut last = capture(true);
        if let FilePlan::Cannot(reason) = plan {
            last.save_failed = Some((SaveFailure::FolderMissing, reason));
        }
        assert!(matches!(
            last.note(),
            PreviewNote::SaveFailed {
                kind: SaveFailure::FolderMissing,
                ..
            }
        ));
    }

    #[test]
    fn the_card_opens_the_editor_on_its_own_picture_with_the_saved_file() {
        let mut last = capture(true);
        // The editor can open on the same picture while the file name is still pending.
        last.saving = true;
        let pending = editor_from_card(&last);
        assert!(Arc::ptr_eq(&pending.picture, &last.bitmap));
        assert_eq!(pending.file, None);
        assert!(pending.file_coming);

        last.saving = false;
        last.saved = Some(PathBuf::from(r"D:\shots\Screenshot 2026-11-26 101500.png"));
        let from = editor_from_card(&last);
        // The picture that went to the clipboard and into the file, not a copy.
        assert!(Arc::ptr_eq(&from.picture, &last.bitmap));
        assert_eq!(from.file, last.saved);
        assert!(!from.file_coming);
    }

    #[test]
    fn without_a_file_the_editor_opens_untitled() {
        // Auto-save off (the default): nothing was written.
        let from = editor_from_card(&capture(false));
        assert_eq!(from.file, None);
        assert!(!from.file_coming);
        // The save failed: the card offers "Save elsewhere"; the editor has no file.
        let mut failed = capture(true);
        failed.save_failed = Some((SaveFailure::FolderMissing, "the folder is gone".to_owned()));
        let from = editor_from_card(&failed);
        assert_eq!(from.file, None);
        assert!(!from.file_coming);
    }

    #[test]
    fn capture_that_went_well_shows_no_preview_with_preview_off() {
        assert!(!preview_wanted(
            &PreviewNote::None,
            &screenshots(false, true)
        ));
        assert!(preview_wanted(
            &PreviewNote::None,
            &screenshots(true, false)
        ));
    }

    #[test]
    fn errors_show_no_preview_with_preview_errors_off() {
        let save_failed = PreviewNote::SaveFailed {
            reason: "the folder is gone".to_owned(),
            kind: SaveFailure::FolderMissing,
        };
        for note in [
            PreviewNote::CopyFailed,
            save_failed,
            PreviewNote::MaybeProtected,
        ] {
            assert!(!preview_wanted(&note, &screenshots(true, false)));
            assert!(preview_wanted(&note, &screenshots(false, true)));
        }
    }

    #[test]
    fn lock_disconnect_sleep_and_display_change_close_the_overlay() {
        let session = |event: u32| overlay_close_reason(WM_WTSSESSION_CHANGE, event as usize);
        assert_eq!(session(WTS_SESSION_LOCK), Some(CloseReason::SessionLocked));
        assert_eq!(
            session(WTS_CONSOLE_DISCONNECT),
            Some(CloseReason::SessionDisconnected)
        );
        assert_eq!(
            session(WTS_REMOTE_DISCONNECT),
            Some(CloseReason::SessionDisconnected)
        );
        assert_eq!(
            overlay_close_reason(WM_POWERBROADCAST, PBT_APMSUSPEND as usize),
            Some(CloseReason::Suspending)
        );
        assert_eq!(
            overlay_close_reason(WM_DISPLAYCHANGE, 32),
            Some(CloseReason::DisplayChanged)
        );
        // The display turning off closes it as a lock does; on or dimmed do not.
        let display = |state| {
            windows_close_reason(
                WM_POWERBROADCAST,
                PBT_POWERSETTINGCHANGE as usize,
                Some(state),
            )
        };
        assert_eq!(display(0), Some(CloseReason::DisplayOff));
        assert_eq!(display(1), None);
        assert_eq!(display(2), None);
    }

    #[test]
    fn a_device_change_waits_for_the_prefix_even_without_duplication_sessions() {
        use idle_trim::Timer;
        let mut trim = IdleTrim::default();
        let mut prefix = Warm::<Option<()>>::default();
        let now = Instant::now();
        let mut retry = DeviceRetry::DisplayOff;
        assert!(prefix.on_held(true, now, || Some(None)));
        assert!(!retry.waits_for_prefix(&prefix));
        assert!(retry.display_on(true));
        assert!(retry.waits_for_prefix(&prefix));

        assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), Timer::Set);
        assert!(!trim.on_timer(retry.waits_for_prefix(&prefix)));
        assert_eq!(trim.on_turn(graphics_in_use(false, &prefix)), Timer::Set);
        assert!(prefix.on_tick(now + warm::LIFE).is_some());
        assert!(!retry.waits_for_prefix(&prefix));
        assert!(trim.on_timer(false));
        assert!(retry.take_if_idle(false));
        assert!(!retry.take_if_idle(false));
    }

    #[test]
    fn switch_back_once_after_display_on_when_the_software_device_is_idle() {
        let mut retry = DeviceRetry::default();
        // Windows sends the initial state when the window registers.
        assert!(!retry.display_on(true));
        retry = DeviceRetry::DisplayOff;
        assert!(!retry.display_on(false));
        assert!(!retry.take_if_idle(false));

        retry = DeviceRetry::DisplayOff;
        assert!(retry.display_on(true));
        assert!(!retry.display_on(true));
        // A capture, a pin or an editor is still using the device.
        assert!(!retry.take_if_idle(true));
        assert!(retry.take_if_idle(false));
        assert!(!retry.take_if_idle(false));

        // A second off notice cancels the queued retry until the next on.
        retry = DeviceRetry::DisplayOff;
        assert!(retry.display_on(true));
        retry = DeviceRetry::DisplayOff;
        assert!(!retry.take_if_idle(false));
        assert!(retry.display_on(true));
        assert!(retry.take_if_idle(false));
    }

    #[test]
    fn unlock_connect_resume_and_other_notices_leave_the_overlay_alone() {
        use windows::Win32::UI::WindowsAndMessaging::{
            PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
            PBT_POWERSETTINGCHANGE, WM_TIMER, WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT,
            WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
        };
        for event in [
            WTS_SESSION_UNLOCK,
            WTS_CONSOLE_CONNECT,
            WTS_REMOTE_CONNECT,
            WTS_SESSION_LOGON,
        ] {
            assert_eq!(
                overlay_close_reason(WM_WTSSESSION_CHANGE, event as usize),
                None
            );
        }
        for event in [
            PBT_APMRESUMEAUTOMATIC,
            PBT_APMRESUMESUSPEND,
            PBT_APMPOWERSTATUSCHANGE,
            PBT_POWERSETTINGCHANGE,
        ] {
            assert_eq!(
                overlay_close_reason(WM_POWERBROADCAST, event as usize),
                None
            );
        }
        assert_eq!(
            overlay_close_reason(WM_TIMER, PBT_APMSUSPEND as usize),
            None
        );
        assert_eq!(overlay_close_reason(WM_SNIP_WAKE, 0), None);
        // A wParam too wide to be a notice code is none of them.
        assert_eq!(
            overlay_close_reason(WM_WTSSESSION_CHANGE, usize::MAX - 8),
            None
        );
    }

    /// A lock, a disconnect, sleep or the display turning off, sent
    /// to Core's hidden window, stops a recording under way (kept; a countdown discarded);
    /// a display change, unlock, resume, a dimmed display or another power setting do not.
    #[test]
    fn lock_disconnect_sleep_and_display_off_stop_a_recording() {
        use windows::Win32::System::SystemServices::{
            GUID_ACDC_POWER_SOURCE, GUID_SESSION_DISPLAY_STATUS,
        };
        use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMESUSPEND, SendMessageW};
        /// A POWERBROADCAST_SETTING with its one DWORD of data.
        #[repr(C)]
        struct Setting {
            guid: windows::core::GUID,
            length: u32,
            data: u32,
        }
        let hwnd = create_core_window().unwrap();
        let (tx, events) = mpsc::channel();
        MAILBOX.set(Some(Mailbox {
            tx,
            hwnd: hwnd.0 as isize,
            watch: Watch::default(),
        }));
        let stops = |msg: u32, wp: u32, lp: isize| {
            // SAFETY: this thread's window, never shown; `lp` is 0 or points to a live local.
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp as usize)), Some(LPARAM(lp))) };
            let whys: Vec<&str> = events
                .try_iter()
                .filter_map(|e| match e {
                    Event::StopRecording(why) => Some(why),
                    _ => None,
                })
                .collect();
            assert!(whys.len() < 2, "{whys:?}");
            whys.first().copied()
        };
        let display = |guid, data: u32| {
            let setting = Setting {
                guid,
                length: 4,
                data,
            };
            stops(
                WM_POWERBROADCAST,
                PBT_POWERSETTINGCHANGE,
                (&raw const setting) as isize,
            )
        };
        let session = |event: u32| stops(WM_WTSSESSION_CHANGE, event, 0);
        assert_eq!(session(WTS_SESSION_LOCK), Some("the session locked"));
        for event in [WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT] {
            assert_eq!(session(event), Some("the session was disconnected"));
        }
        assert_eq!(
            stops(WM_POWERBROADCAST, PBT_APMSUSPEND, 0),
            Some("the PC is going to sleep")
        );
        assert_eq!(
            display(GUID_SESSION_DISPLAY_STATUS, 0),
            Some("the display turned off")
        );
        // On, dimmed; another setting; a notice without its setting.
        assert_eq!(display(GUID_SESSION_DISPLAY_STATUS, 1), None);
        assert_eq!(display(GUID_SESSION_DISPLAY_STATUS, 2), None);
        assert_eq!(display(GUID_ACDC_POWER_SOURCE, 0), None);
        assert_eq!(stops(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, 0), None);
        // The recording goes on; the helper stops it ("display lost") if its target is gone.
        assert_eq!(stops(WM_DISPLAYCHANGE, 32, 0), None);
        assert_eq!(session(WTS_SESSION_UNLOCK), None);
        assert_eq!(stops(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, 0), None);
        MAILBOX.set(None);
        // SAFETY: made on this thread above and not used afterwards.
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn only_instant_copies_take_the_clipboard_number_at_key_down() {
        let seen = Instant::now();
        for (hook, expected) in [
            (HookEvent::Trigger(Trigger::Screenshot, seen), 0),
            (HookEvent::WindowCopy(seen), 0),
            (HookEvent::WindowCapture(23, seen), 1),
            (HookEvent::Trigger(Trigger::WindowNow, seen), 1),
            (HookEvent::Trigger(Trigger::FullScreenNow, seen), 1),
        ] {
            let mut reads = 0;
            let event = hook_event(hook, || {
                reads += 1;
                41
            });
            assert_eq!(reads, expected, "before the first freeze");
            if expected == 1 {
                let Event::InstantCapture(request, at) = event else {
                    panic!("instant copy needs its key-down ticket");
                };
                assert_eq!(at, seen);
                let window = match hook {
                    HookEvent::WindowCapture(hwnd, _) => Some(hwnd),
                    HookEvent::Trigger(Trigger::WindowNow, _) => Some(0),
                    _ => None,
                };
                assert_eq!(request.window, window);
            }
        }
    }

    /// The hook's callback, on a thread of its own, hands a trigger
    /// straight to the UI thread: the event, with the moment the hook saw the key, and the
    /// wake message to Core's hidden window.
    #[test]
    fn a_hook_trigger_reaches_the_ui_thread_with_its_hook_time() {
        let hwnd = create_core_window().unwrap();
        let (tx, events) = mpsc::channel();
        let sink = hook_sink(Mailbox {
            tx,
            hwnd: hwnd.0 as isize,
            watch: Watch::default(),
        });
        let seen = Instant::now();
        std::thread::spawn(move || sink(HookEvent::Trigger(Trigger::Screenshot, seen)))
            .join()
            .unwrap();
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; `hwnd` is this thread's window, never shown.
        let woken =
            unsafe { PeekMessageW(&mut msg, Some(hwnd), WM_SNIP_WAKE, WM_SNIP_WAKE, PM_REMOVE) }
                .as_bool();
        // SAFETY: made on this thread above and not used afterwards.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert!(woken, "the wake message came from the hook's thread");
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Trigger(Trigger::Screenshot, Some(at))) if at == seen
        ));
    }

    /// Windows settings kept in memory.
    #[derive(Default)]
    struct Values(std::collections::HashMap<(String, String), String>);

    impl Store for Values {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.0.get(&(key.to_owned(), value.to_owned())).cloned()
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let k = (key.to_owned(), value.to_owned());
            match data {
                Some(d) => self.0.insert(k, d.to_owned()),
                None => self.0.remove(&k),
            };
        }
    }

    /// Record the file a restarted Core would find before and after each store write.
    /// No registry handle, desktop notification or running Core is involved.
    fn interrupt_installation(removing: bool) {
        struct Cut {
            journal: Vec<u8>,
            values: Values,
        }
        struct Traced {
            file: PathBuf,
            values: Values,
            cuts: Rc<RefCell<Vec<Cut>>>,
        }
        impl Traced {
            fn cut(&self) {
                self.cuts.borrow_mut().push(Cut {
                    journal: std::fs::read(&self.file).unwrap(),
                    values: Values(self.values.0.clone()),
                });
            }
        }
        impl Store for Traced {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.values.read(key, value)
            }
            fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
                self.cut();
                self.values.write(key, value, data);
                self.cut();
            }
        }
        let dir = scratch_dir("journal-interruption");
        let file = dir.join("journal.toml");
        let cuts = Rc::new(RefCell::new(Vec::new()));
        let mut original = Values::default();
        original.write(PRINT_SCREEN.key, PRINT_SCREEN.value, Some("1"));
        original.write(STARTUP.key, STARTUP.value, Some("earlier command"));
        original.write(STARTUP.key, "unrelated", Some("untouched"));
        let mut system = System {
            journal: Some(Journal::open(&file).unwrap()),
            store: Box::new(Traced {
                file: file.clone(),
                values: Values(original.0.clone()),
                cuts: Rc::clone(&cuts),
            }),
            apply: true,
            notify_shell: false,
            exited: true,
        };
        let mut settings = Settings::default();
        settings.shortcuts.always_win_shift_s = true;
        settings.screenshots.notification = Notification::Windows;
        settings.shortcuts.take_print_screen = true;
        settings.general.start_at_sign_in = true;
        let status = system.apply_choices(&settings, false);
        assert!(matches!(status, Some(AlwaysStatus::NeedsUserStep(_))));
        let all = std::fs::read(&file).unwrap();
        assert_eq!(Journal::open(&file).unwrap().pending().len(), 10);
        if removing {
            cuts.borrow_mut().clear();
            crate::cleanup::undo_system_changes(&dir, system.store.as_mut()).unwrap();
            assert!(Journal::open(&file).unwrap().pending().is_empty());
        }
        drop(system);
        let cuts = cuts.take();
        assert_eq!(cuts.len(), 20);
        for (i, mut cut) in cuts.into_iter().enumerate() {
            assert!(cut.journal == all, "missing original at step {i}");
            std::fs::write(&file, cut.journal).unwrap();
            crate::cleanup::undo_system_changes(&dir, &mut cut.values).unwrap();
            assert!(
                cut.values.0 == original.0,
                "wrong final settings at step {i}"
            );
            assert!(Journal::open(&file).unwrap().pending().is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn first_start_records_every_original_before_changing_a_setting() {
        interrupt_installation(false);
    }

    #[test]
    fn uninstall_keeps_every_original_until_the_last_write_is_checked() {
        interrupt_installation(true);
    }

    #[test]
    fn applying_a_switch_reads_the_original_once_and_always_verifies_the_write() {
        struct Count {
            values: Values,
            reads: Rc<Cell<usize>>,
            keys: Rc<Cell<usize>>,
        }
        impl Store for Count {
            fn read(&self, key: &str, value: &str) -> Option<String> {
                self.reads.set(self.reads.get() + 1);
                self.values.read(key, value)
            }
            fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
                self.values.write(key, value, data);
            }
            fn has_key(&self, _: &str) -> bool {
                self.keys.set(self.keys.get() + 1);
                true
            }
        }

        let dir = app_test_path("switch-reads");
        let file = dir.join("journal.toml");
        let _ = std::fs::remove_file(&file);
        let mut values = Values::default();
        values.write(PRINT_SCREEN.key, PRINT_SCREEN.value, Some("1"));
        let reads = Rc::new(Cell::new(0));
        let keys = Rc::new(Cell::new(0));
        let mut system = System {
            journal: Some(Journal::open(&file).unwrap()),
            store: Box::new(Count {
                values,
                reads: Rc::clone(&reads),
                keys: Rc::clone(&keys),
            }),
            apply: true,
            notify_shell: false,
            exited: true,
        };
        system.set(&PRINT_SCREEN, "0");
        assert_eq!((reads.take(), keys.take()), (2, 0));
        system.set(&PRINT_SCREEN, "0");
        assert_eq!((reads.take(), keys.take()), (1, 0));
        system.set(&STARTUP, "command");
        assert_eq!((reads.take(), keys.take()), (2, 1));
        system.restore(&PRINT_SCREEN);
        system.restore(&STARTUP);
        assert_eq!(reads.get(), 2);
        assert!(Journal::open(&file).unwrap().pending().is_empty());
        assert_eq!(
            system
                .store
                .read(PRINT_SCREEN.key, PRINT_SCREEN.value)
                .as_deref(),
            Some("1")
        );
        assert_eq!(system.store.read(STARTUP.key, STARTUP.value), None);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_trim_makes_the_next_prefix_warm_even_before_the_quiet_period_ends() {
        let dir = app_test_path("trim-prefix");
        let mut app = headless_app(&dir);
        app.renderer = Some(Rc::new(
            Renderer::new(snip_render::Backend::Software).unwrap(),
        ));
        let now = Instant::now();
        app.prefix_warm.on_turn(true, || now);
        app.prefix_warm.on_turn(false, || now);
        let after_trim = now + idle_trim::DELAY;
        assert!(!app.prefix_warm.on_prefix(after_trim));
        app.on_idle_trim_timer();
        assert!(app.prefix_warm.on_prefix(after_trim));
        assert!(!app.prefix_warm.on_prefix(after_trim));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_trim_releases_a_screenshot_replaced_by_a_recording_card() {
        let dir = app_test_path("replaced-card");
        let mut app = headless_app(&dir);
        let mut last = capture(false);
        last.preview_open = true;
        let picture = Arc::downgrade(&last.bitmap);
        app.last = Some(last);
        app.show_clip_card(
            CLIP_IDS,
            ClipNotice::Message {
                title: "Recording stopped",
                line: "Disk full",
            },
            false,
        );
        app.on_idle_trim_timer();
        assert!(picture.upgrade().is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads a 1024 x 512 picture back on `renderer`'s device, as a capture does.
    fn read_a_capture_back(renderer: &Renderer) {
        let layout = Layout::new(vec![monitor(1, 0, 1024, 512)]).unwrap();
        let picture = Bitmap::new(snip_geometry::Size { w: 1024, h: 512 });
        let frozen =
            snip_capture::Frozen::from_pictures(&renderer.device(), &layout, &[picture]).unwrap();
        let region = Region::Rect(layout.monitors()[0].bounds);
        let mut readback = snip_capture::start_read(&frozen, &region).unwrap();
        while readback.poll().unwrap().is_none() {
            std::thread::yield_now();
        }
    }

    /// The staging textures of a capture taken while an editor is open stay for the next
    /// one, which is faster with them; those of a lost device go at once.
    #[test]
    fn the_staging_textures_stay_for_the_next_capture_and_go_with_a_lost_device() {
        let dir = app_test_path("staging-trim");
        let mut app = headless_app(&dir);
        let renderer = Rc::new(Renderer::new(snip_render::Backend::Software).unwrap());
        app.renderer = Some(Rc::clone(&renderer));
        app.device_generation = renderer.generation();
        app.editors.push(hidden_editor(false));

        let device = renderer.device();
        app.delay_pending.store(true, Ordering::Release);
        app.schedule_idle_trim();
        read_a_capture_back(&renderer);
        app.delay_pending.store(false, Ordering::Release);
        app.schedule_idle_trim();
        app.on_idle_trim_timer();
        assert_eq!(snip_capture::kept_staging(&device), 1, "for the next one");

        renderer.simulate_device_lost();
        assert!(renderer.recover_if_lost().unwrap());
        app.follow_device();
        assert_eq!(snip_capture::kept_staging(&device), 0, "the lost device's");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An older success returning with a refused error cannot displace its recovery.
    #[test]
    fn a_refused_notification_brings_the_card_for_its_capture() {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview = true;
        p.copy(1);
        let ordinary = p.notices.try_recv().unwrap();
        p.app.on_saved(1, disk_full());
        p.app.show_waiting();
        let failure = p.notices.try_recv().unwrap();
        p.copy(2);
        drop(p.notices.try_recv().unwrap());
        p.app.on_notification_returned(ordinary);
        p.expect_no_more();
        p.app.on_notification_returned(failure);
        p.expect_first_error();
    }

    /// A clipboard locked by another program: the copy fails after its retries,
    /// and the auto-save `on_read` queued beside it still writes the file; the card says the
    /// copy failed. Headless, with no clipboard: the steps `on_read` takes, minus the copy.
    #[test]
    fn a_failed_copy_still_writes_the_auto_saved_file() {
        let dir = app_test_path("copy-failed");
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("shots");
        std::fs::create_dir_all(&folder).unwrap();
        let mut app = headless_app(&dir);
        let id = 1;
        app.stage = Stage::Copying(id);
        app.last = Some(LastCapture::new(
            id,
            Arc::new(Bitmap::new(snip_geometry::Size { w: 4, h: 4 })),
            false,
            true,
            true,
        ));
        let name = "Screenshot 2026-12-04 101500.png".to_owned();
        let target = SaveTarget::Auto {
            folder: folder.clone(),
            name: name.clone(),
        };
        app.queue_save(id, target, ImageFormat::Png);
        let lines = crate::logging::events(|| {
            app.on_copied(
                id,
                Err(snip_output::ClipError::Busy),
                Instant::now(),
                Default::default(),
            );
        });
        assert!(
            lines.contains("capture: not copied") && lines.contains("stage=\"open\""),
            "{lines}"
        );
        assert!(!lines.contains("capture: on the clipboard"));
        let stale = crate::logging::events(|| {
            app.on_copied(id + 1, Ok(()), Instant::now(), Default::default());
            app.on_copied(
                id + 2,
                Err(snip_output::ClipError::Busy),
                Instant::now(),
                Default::default(),
            );
            app.editor_folder_failed(0, "private-destination");
        });
        assert_eq!(stale.matches("stale=true").count(), 2);
        assert!(
            stale.contains("capture: not copied") && stale.contains("capture: on the clipboard")
        );
        assert!(!stale.contains("private-destination"));
        assert_eq!(app.stage, Stage::Answered(id, false));
        let last = app.last.as_ref().expect("the capture stays for its card");
        assert!(
            last.copy == CopyEnd::Failed && last.saving,
            "the save goes on"
        );
        assert!(matches!(last.note(), PreviewNote::CopyFailed));

        let file = folder.join(&name);
        let start = Instant::now();
        while !file.exists() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.run_pending();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.run_pending();
        assert!(file.exists(), "the auto-saved file was written");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// While selecting, the magnifier's hint: the overlay's count of its Ctrl hint goes
    /// into the settings file (`[screenshots] magnifier_hint_shown`) and the settings in use.
    #[test]
    fn the_magnifier_hint_count_is_written_to_the_settings_file() {
        let dir = app_test_path("magnifier-hint");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.toml");
        let mut app = headless_app(&dir);
        app.remember_magnifier_hint(2);
        assert_eq!(app.settings.screenshots.magnifier_hint_shown, 2);
        app.settings_writer.flush();
        let written = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written.screenshots.magnifier_hint_shown, 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The session's end (WM_ENDSESSION's handler) writes a choice still on its way to the
    /// settings file before it returns, as Core's own end does.
    #[test]
    fn the_session_end_writes_pending_settings() {
        let dir = app_test_path("session-end");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.toml");
        let mut app = headless_app(&dir);
        app.remember_zones_hint(3);
        assert!(flush_settings_for_session_end());
        let written = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written.screenshots.zones_hint_shown, 3);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wake from the copy thread that `pump` takes after the loop's look is not lost: the
    /// loop sees it was woken and looks again instead of waiting up to 20 ms.
    #[test]
    fn a_wake_taken_by_pump_is_remembered() {
        let dir = app_test_path("wake");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        app.run_pending();
        app.woken = false;
        (app.mailbox.waker())();
        assert!(app.pump());
        assert!(app.woken);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The session's end lets go of the picture a clipboard PNG waits for while the capture
    /// is still read back: the PNG worker stops waiting at once, so rendering the clipboard
    /// (which this thread joins) cannot wait for this thread.
    #[test]
    fn the_session_end_lets_go_of_a_picture_still_due() {
        let (picture, later) = snip_output::picture_channel();
        let due = Rc::new(RefCell::new(Some(picture)));
        DUE_PICTURE.set(Rc::downgrade(&due));
        drop_due_picture();
        assert!(later.is_closed());
        // The reading still holds its feed; on_read then sends nothing.
        assert!(due.borrow().is_none());
    }

    /// Links always wait for a selection, even if Full screen is remembered.
    #[test]
    fn a_link_with_a_mode_or_a_delay_never_takes_the_whole_screen_by_itself() {
        use ModeName::{Freeform, FullScreen, Rectangle, Window};
        assert_eq!(link_mode(Some(FullScreen), None, Rectangle), Rectangle);
        assert_eq!(link_mode(None, Some(FullScreen), Window), Rectangle);
        assert_eq!(link_mode(None, None, FullScreen), Rectangle);
        assert_eq!(
            link_mode(Some(Window), Some(FullScreen), FullScreen),
            Window
        );
        assert_eq!(link_mode(None, Some(Freeform), FullScreen), Freeform);
        assert_eq!(link_mode(None, None, Window), Window);
        assert_eq!(link_mode(None, None, Rectangle), Rectangle);
    }

    /// Windows may open the `ms-screenclip:` link for a press the keyboard hook
    /// already took. That press starts one capture; a link later on is a press of its
    /// own. Headless: a capture taken up is counted and goes no further.
    #[test]
    fn a_link_right_after_a_hooked_key_starts_no_second_capture() {
        let dir = app_test_path("link-echo");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        let link = ClipRequest {
            kind: ClipKind::Screenshot,
            shortcut: Some(snip_settings::Shortcuts::default().screenshot),
            mode: None,
            delay_seconds: 0,
        };
        let pressed = Instant::now();
        app.handle_event(hook_event(
            HookEvent::ScreenClip(link.shortcut.unwrap(), Trigger::Screenshot, pressed),
            || panic!(),
        ));
        app.on_link(link, pressed + Duration::from_millis(150));
        assert_eq!(app.captures_started(), 1);
        app.on_link(link, pressed + crate::command::LINK_ECHO);
        assert_eq!(app.captures_started(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `OpenScreenshotFolderErrorTitle`: "Open screenshots folder" in an
    /// editor's More menu, with no such folder, says "Couldn't open screenshots folder" in
    /// that editor's toast, as the clip window says its own (one design), and opens nothing.
    /// Headless, with a hidden editor.
    #[test]
    fn an_editor_s_screenshots_folder_that_cannot_open_says_so_in_its_toast() {
        use snip_render::ControlId;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP};
        let dir = app_test_path("editor-folder");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        app.settings.screenshots.folder = dir.join("missing").to_string_lossy().into_owned();
        let editor = hidden_editor(false);
        let click = |id: ControlId| {
            let r = editor.control_rect(id).unwrap();
            let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            let lp = LPARAM((((y as u16 as u32) << 16) | (x as u16 as u32)) as isize);
            let hwnd = HWND(editor.hwnd() as *mut core::ffi::c_void);
            // SAFETY: the editor's own window, on its thread.
            unsafe {
                SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp));
                SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
            }
        };
        click(ControlId::More);
        click(ControlId::MoreFolder);
        app.editors.push(editor);
        app.serve_editors();
        assert!(app.editors[0].toast().is_none(), "the worker replies later");
        while app.editors[0].toast().is_none() {
            let event = app.events.recv_timeout(Duration::from_secs(3)).unwrap();
            app.handle_event(event);
        }
        assert_eq!(
            app.editors[0].toast().as_deref(),
            Some("Couldn\u{2019}t open screenshots folder")
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quit with an unsaved editor waits for its question (painted in the editor, not a
    /// modal call); its Cancel keeps Core running and ends the round.
    #[test]
    fn quit_waits_for_the_unsaved_question_and_its_cancel_keeps_core_running() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_KEYDOWN};
        let dir = app_test_path("quit-unsaved");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = headless_app(&dir);
        app.editors.push(hidden_editor(true));
        app.on_command(Command::Quit);
        assert!(app.editors[0].asking());
        assert!(
            !app.quit && app.unsaved_round.is_some(),
            "waits for the answer"
        );
        let hwnd = HWND(app.editors[0].hwnd() as *mut core::ffi::c_void);
        // SAFETY: the editor's own window, on its thread.
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0.into())), None) };
        app.serve_editors();
        assert!(app.editors[0].is_open() && !app.editors[0].asking());
        assert!(!app.quit && app.unsaved_round.is_none(), "cancelled");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_paste_without_a_file_asks_when_facet_ends() {
        use snip_output::clipboard::Pasted;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_CLOSE};

        let dir = scratch_dir("paste-quit");
        let mut app = headless_app(&dir);
        app.settings.screenshots.auto_copy_edits = false;
        let image = filled(64, 48, [255; 4]);
        let path = dir.join("on-disk.png");
        std::fs::write(&path, snip_output::encode_png(&image)).unwrap();
        let open = |app: &mut App, pasted| {
            let picture =
                crate::open_picture::read_clipboard_picture_unlocked(|| Ok(pasted)).unwrap();
            app.open_picture_while(picture, &|| true).unwrap();
            app.serve_editors();
        };
        open(&mut app, Pasted::File(path));
        assert_eq!(UNSAVED_EDITORS.get(), 0);
        open(&mut app, Pasted::Image(image.clone(), "PNG"));
        assert_eq!(UNSAVED_EDITORS.get(), 1);
        assert!(matches!(
            EndBlock::default().query(UNSAVED_EDITORS.get(), 0),
            EndAnswer::Block { .. }
        ));
        for quit in [false, true] {
            app.ask_unsaved_editors(quit);
            assert!(!app.quit && !app.editors[0].asking() && app.editors[1].asking());
            app.editors[1].answer_question_for_tests(snip_win::CloseChoice::Cancel);
            app.serve_editors();
            assert!(!app.quit && app.unsaved_round.is_none());
        }
        // Closing just the paste still discards it without a question.
        let hwnd = HWND(app.editors[1].hwnd() as *mut _);
        // SAFETY: this test's hidden editor on this thread.
        unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
        app.serve_editors();
        assert_eq!(app.editors.len(), 1);
        open(&mut app, Pasted::Image(image, "PNG"));
        let (release, gate) = mpsc::channel();
        app.editors[1].save_slowly_for_tests(&dir.join("saved.png"), gate);
        release.send(()).unwrap();
        assert!(app.editors[1].settle_saves());
        app.on_command(Command::Quit);
        assert!(app.quit && UNSAVED_EDITORS.get() == 0);
        let before = app.editors.len();
        let late = (
            Arc::new(filled(64, 48, [255; 4])),
            EditorSource::Paste,
            None,
        );
        assert!(app.open_picture_while(late, &|| true).is_err());
        assert_eq!(app.editors.len(), before);
        assert_eq!(app.unsaved_editors(), 0);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Quit first waits for a save still running, in a window left open or closed already.
    /// One that fails brings the window back and Core stays, also when the picture had no
    /// edits: that file would have been its only copy.
    #[test]
    fn quit_waits_for_a_running_save_and_stays_when_it_fails() {
        let dir = app_test_path("quit-saving");
        for (lands, closed, edited) in [
            (true, false, true),
            (true, true, true),
            (true, true, false),
            (false, false, true),
            (false, true, true),
            (false, false, false),
            (false, true, false),
        ] {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut app = headless_app(&dir);
            let path = dir.join("saved.png");
            if !lands {
                // A folder in the file's place.
                std::fs::create_dir(&path).unwrap();
            }
            let editor = hidden_editor(edited);
            let (release, gate) = mpsc::channel();
            editor.save_slowly_for_tests(&path, gate);
            if closed {
                assert!(!editor.ask_close() && editor.is_closing());
            }
            app.editors.push(editor);
            release.send(()).unwrap();
            app.on_command(Command::Quit);
            assert_eq!(app.quit, lands, "{closed} {edited}");
            assert_eq!(path.is_file(), lands);
            assert!(app.unsaved_round.is_none());
            assert!(lands || !app.editors[0].is_closing(), "back");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cancel ends the round there and then, whatever another editor saves meanwhile: no
    /// later save makes Core quit.
    #[test]
    fn cancel_ends_the_quit_whatever_is_saved_later() {
        let dir = app_test_path("quit-cancel");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = headless_app(&dir);
        app.editors.push(hidden_editor(true));
        app.editors.push(hidden_editor(true));
        app.on_command(Command::Quit);
        assert!(app.editors[0].asking() && !app.editors[1].asking());
        // The other window is saved and closed while the first asks.
        let (release, gate) = mpsc::channel();
        app.editors[1].save_slowly_for_tests(&dir.join("b.png"), gate);
        assert!(!app.editors[1].ask_close() && app.editors[1].is_closing());
        release.send(()).unwrap();
        app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Cancel);
        app.serve_editors();
        assert!(!app.quit && app.unsaved_round.is_none());
        // The first one's edits saved by hand later.
        let (release, gate) = mpsc::channel();
        app.editors[0].save_slowly_for_tests(&dir.join("a.png"), gate);
        release.send(()).unwrap();
        // The other window closes by itself once its file is written.
        assert!(app.editors.iter().all(Editor::settle_saves));
        app.serve_editors();
        assert!(!app.quit && app.editors.len() == 1);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same with a second question open: closed by hand while the first asks, or open
    /// already when Quit came.
    #[test]
    fn cancel_ends_the_quit_while_another_window_asks() {
        use snip_win::CloseChoice;
        let dir = app_test_path("quit-cancel-two");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = headless_app(&dir);
        app.editors.push(hidden_editor(true));
        app.editors.push(hidden_editor(true));
        app.on_command(Command::Quit);
        assert!(!app.editors[1].ask_close() && app.editors[1].asking());
        app.editors[0].answer_question_for_tests(CloseChoice::Cancel);
        app.serve_editors();
        assert!(app.unsaved_round.is_none());
        let (release, gate) = mpsc::channel();
        app.editors[0].save_slowly_for_tests(&dir.join("a.png"), gate);
        release.send(()).unwrap();
        app.editors[0].settle_saves();
        app.editors[1].answer_question_for_tests(CloseChoice::Discard);
        app.serve_editors();
        assert!(!app.quit && app.editors.len() == 1);
        // Asked before Quit: its Cancel is the answer to both.
        app.editors[0].mark_modified_for_tests();
        assert!(!app.editors[0].ask_close() && app.editors[0].asking());
        app.on_command(Command::Quit);
        assert!(app.unsaved_round.is_some());
        app.editors[0].answer_question_for_tests(CloseChoice::Cancel);
        app.serve_editors();
        assert!(!app.editors[0].asking() && app.unsaved_round.is_none());
        // Quit asked for again starts anew.
        app.on_command(Command::Quit);
        app.editors[0].answer_question_for_tests(CloseChoice::Discard);
        app.serve_editors();
        assert!(app.quit);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that fails while another window asks ends the quit too, also of a picture
    /// without edits.
    #[test]
    fn a_save_that_fails_while_another_window_asks_ends_the_quit() {
        let dir = app_test_path("quit-failure-two");
        let _ = std::fs::remove_dir_all(&dir);
        // A folder in the file's place.
        let path = dir.join("saved.png");
        std::fs::create_dir_all(&path).unwrap();
        let mut app = headless_app(&dir);
        app.editors.push(hidden_editor(true));
        app.editors.push(hidden_editor(false));
        app.on_command(Command::Quit);
        assert!(app.editors[0].asking());
        let (release, gate) = mpsc::channel();
        app.editors[1].save_slowly_for_tests(&path, gate);
        assert!(!app.editors[1].ask_close() && app.editors[1].is_closing());
        release.send(()).unwrap();
        app.editors[1].settle_saves();
        app.serve_editors();
        app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
        app.serve_editors();
        assert!(!app.quit && app.editors.len() == 1);
        assert!(!app.editors[0].is_closing(), "back");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hidden_editor(edited: bool) -> Editor {
        let editor = Editor::open_with(
            Arc::new(Bitmap::new(snip_geometry::Size { w: 200, h: 100 })),
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        if edited {
            editor.mark_modified_for_tests();
        }
        editor
    }

    #[test]
    fn dropping_the_save_queue_releases_even_the_jobs_that_never_started() {
        let (jobs, receiver) = mpsc::channel();
        let pending = Arc::new(UnderWay::default());
        let worker = SaveWorker {
            under_way: Arc::clone(&pending),
            jobs: Some(jobs),
            thread: None,
        };
        let dir = scratch_dir("save-never-started");
        let make = |capture| SaveJob {
            capture,
            picture: SavePicture::Encode(
                Arc::new(filled(3, 5, [20, 40, 80, 255])),
                ImageFormat::Png,
            ),
            target: SaveTarget::Exact(Replacement::new(dir.join(format!("{capture}.png")))),
            pin: None,
        };
        assert!(worker.queue(make(1)));
        assert!(worker.queue(make(2)));
        assert_eq!(pending.wait(Duration::ZERO), 2);
        drop(receiver);
        assert_eq!(pending.wait(Duration::ZERO), 0);
        assert!(!worker.queue(make(3)));
        assert_eq!(pending.wait(Duration::ZERO), 0);
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_panicking_save_fails_once_and_the_next_picture_still_saves() {
        let dir = scratch_dir("save-panic");
        let old = dir.join("old.png");
        let next = dir.join("next.png");
        std::fs::write(&old, b"before").unwrap();
        let pixels = Arc::new(filled(23, 17, [17, 81, 200, 255]));
        let make = |capture, path: &Path, pin| SaveJob {
            capture,
            picture: SavePicture::Encode(Arc::clone(&pixels), ImageFormat::Png),
            target: SaveTarget::Exact(Replacement::new(path.to_owned())),
            pin,
        };
        let (post, events) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let worker = SaveWorker::start_with(move |event| {
            if matches!(event, Event::Call(_)) {
                // Both jobs are in the queue when the pin's encoder hands over its bytes.
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                panic!("pin handoff failed");
            }
            post.send(event).unwrap();
        })
        .unwrap();
        let pending = Arc::clone(&worker.under_way);
        assert!(worker.queue(make(1, &old, Some(PinId(1)))));
        assert!(worker.queue(make(2, &next, None)));
        resume.send(()).unwrap();
        drop(worker);
        assert_eq!(pending.wait(Duration::ZERO), 0);
        assert!(matches!(
            events.try_recv(),
            Ok(Event::PinPngFailed(PinId(1)))
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Saved {
                capture: 1,
                outcome: SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::Other,
                    ..
                },
                ..
            })
        ));
        assert_eq!(std::fs::read(&old).unwrap(), b"before");
        let Event::Saved {
            capture: 2,
            outcome,
            ..
        } = events.try_recv().unwrap()
        else {
            panic!("missing second result");
        };
        assert_eq!(outcome, SaveOutcome::Saved(next.clone()));
        assert_eq!(
            std::fs::read(next).unwrap(),
            snip_output::encode_for_file(&pixels, ImageFormat::Png)
        );
        assert!(events.try_recv().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_first_save_after_the_worker_ended_starts_a_new_one() {
        let dir = scratch_dir("save-ended");
        let path = dir.join("first.png");
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || drop(rx));
        let end = Instant::now() + Duration::from_secs(5);
        while !thread.is_finished() {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        let mut saver = Some(SaveWorker {
            under_way: SAVES.with(Arc::clone),
            jobs: Some(tx),
            thread: Some(thread),
        });
        let (post, events) = mpsc::channel();
        let pixels = Arc::new(filled(23, 17, [17, 81, 200, 255]));
        let job = SaveJob {
            capture: 3,
            picture: SavePicture::Encode(Arc::clone(&pixels), ImageFormat::Png),
            target: SaveTarget::Exact(Replacement::new(path.clone())),
            pin: None,
        };
        assert!(SaveWorker::send(&mut saver, job, || {
            SaveWorker::start_with(move |event| post.send(event).unwrap())
        }));
        drop(saver);
        assert_eq!(SAVES.with(|s| s.wait(Duration::ZERO)), 0);
        let Event::Saved {
            capture: 3,
            outcome,
            ..
        } = events.try_recv().unwrap()
        else {
            panic!("missing result");
        };
        assert_eq!(outcome, SaveOutcome::Saved(path.clone()));
        assert_eq!(
            std::fs::read(path).unwrap(),
            snip_output::encode_for_file(&pixels, ImageFormat::Png)
        );
        assert!(events.try_recv().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn notification_save_and_open_leave_core_free_while_encoding() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-recover-{}", std::process::id()));
        let original = Arc::new(filled(23, 17, [17, 81, 200, 255]));
        let (release, gate) = mpsc::channel();
        let mut kept = Kept::new(1, Arc::clone(&original), None, true);
        kept.let_go_with(move |source, stop| {
            gate.recv().unwrap();
            snip_output::encode::encode_png_fast(source, stop)
        });
        let (post, events) = mpsc::channel();
        let worker = SaveWorker::start_with(move |event| post.send(event).unwrap()).unwrap();
        let paths = [
            (dir.join("first.png"), ImageFormat::Png),
            (dir.join("again.jpg"), ImageFormat::Jpg),
        ];
        // A windowless Core turn, with the same save worker and a channel in
        // place of posting a wake to the hidden window.
        let (ping, inbox) = mpsc::channel();
        let (reply, pong) = mpsc::channel();
        std::thread::scope(|scope| {
            let jobs = &worker;
            let targets = &paths;
            let core = scope.spawn(move || {
                for (path, format) in targets {
                    let picture = SavePicture::notification(&kept, *format);
                    assert!(jobs.queue(SaveJob {
                        capture: kept.id,
                        picture,
                        target: SaveTarget::Exact(Replacement::new(path.clone())),
                        pin: None,
                    }));
                }
                let source = kept.picture();
                let open = std::thread::spawn(move || source.get().unwrap());
                drop(kept); // Eviction must not invalidate any of the three clicks.
                reply.send(inbox.recv().unwrap()).unwrap();
                open.join().unwrap()
            });
            ping.send(42).unwrap();
            let answered = pong.recv_timeout(Duration::from_secs(5));
            release.send(()).unwrap();
            assert!(*core.join().unwrap() == *original);
            assert_eq!(answered, Ok(42));
        });
        drop(worker);
        for (path, format) in paths {
            let Event::Saved {
                capture: 1,
                outcome,
                ..
            } = events.try_recv().unwrap()
            else {
                panic!("missing save")
            };
            assert_eq!(outcome, SaveOutcome::Saved(path.clone()));
            assert_eq!(
                std::fs::read(path).unwrap(),
                snip_output::encode_for_file(&original, format)
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pin_save_releases_the_full_bitmap_before_posting_its_png() {
        let dir = app_test_path("save-source");
        let picture = Arc::new(filled(23, 19, [10, 200, 30, 255]));
        let original = Arc::downgrade(&picture);
        let expected = snip_output::drag_thumbnail(&picture);
        let pin = PinId(12);
        let job = pinned_save_job(
            9,
            picture,
            dir.clone(),
            "picture.png".into(),
            ImageFormat::Png,
            pin,
        );
        let mut given = None;
        let outcome = save(job.picture, &job.target, job.pin, |to, png, thumb| {
            assert_eq!(to, pin);
            assert!(thumb == expected);
            given = Some((png, original.strong_count()));
        });
        let SaveOutcome::Saved(file) = outcome else {
            panic!("not saved: {outcome:?}");
        };
        let (png, held) = given.unwrap();
        assert_eq!(*png, std::fs::read(&file).unwrap());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(held, 0, "the encoded bytes are enough for the file write");
    }

    #[test]
    fn a_queued_pin_save_cannot_replace_a_newer_editor_save() {
        let dir = app_test_path("late-pin-save");
        let path = dir.join("picture.png");
        let job = SaveJob {
            capture: PIN_SAVE,
            picture: SavePicture::Pin(Arc::new(vec![1]), ImageFormat::Png),
            target: SaveTarget::Exact(Replacement::new(path.clone())),
            pin: None,
        };
        let newer = Replacement::new(path.clone());
        assert_eq!(
            newer.write(b"masked", ImageFormat::Png),
            SaveOutcome::Saved(path.clone())
        );
        drop(newer);
        assert!(matches!(
            save(job.picture, &job.target, job.pin, |_, _, _| unreachable!()),
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Superseded,
                ..
            }
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"masked");
        // A failed newer attempt has placed nothing, so an earlier write can still land.
        let earlier = Replacement::new(path.clone());
        assert!(matches!(
            Replacement::new(path.clone()).write(&[], ImageFormat::Png),
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Encode,
                ..
            }
        ));
        assert_eq!(
            earlier.write(b"complete", ImageFormat::Png),
            SaveOutcome::Saved(path.clone())
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"complete");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_notification_picture_reports_failure_without_overwriting() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("existing.png");
        std::fs::write(&target, b"keep").unwrap();
        let mut kept = KeptCaptures::default();
        kept.keep(Kept::new(
            1,
            Arc::new(filled(3, 5, [255; 4])),
            Some(dir.join("missing.png")),
            true,
        ));
        kept.trim_idle();
        let check = |picture: SavePicture, target: &SaveTarget, stage| {
            let start = Instant::now();
            let format = picture.format();
            let out = save(picture, target, None, |_, _, _| unreachable!());
            assert!(
                matches!(&out, SaveOutcome::NeedsOtherFolder { stage: actual, .. } if *actual == stage)
            );
            let lines = crate::logging::events(|| log_save(1, target, format, &out, start));
            assert_eq!(lines.matches("save worker finished").count(), 1);
            assert!(lines.contains(&format!("stage={stage:?}")) && lines.contains("format=Png"));
            assert!(!lines.contains("existing.png") && !lines.contains("missing.png"));
        };
        use snip_output::SaveStage;
        let file = SaveTarget::Exact(Replacement::new(target.clone()));
        check(
            SavePicture::notification(kept.get(1).unwrap(), ImageFormat::Png),
            &file,
            SaveStage::Decode,
        );
        check(
            SavePicture::Pin(Arc::new(Vec::new()), ImageFormat::Png),
            &file,
            SaveStage::Encode,
        );
        let sub = dir.join("cannot-replace-directory");
        std::fs::create_dir_all(&sub).unwrap();
        check(
            SavePicture::Pin(Arc::new(vec![1]), ImageFormat::Png),
            &SaveTarget::Exact(Replacement::new(sub)),
            SaveStage::Replace,
        );
        assert_eq!(std::fs::read(target).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two captures named for the same second (taken within it, or the
    /// clock set back) keep both files: Core's auto-save and a recording's file name both
    /// number the second one, and the first is left as it was.
    #[test]
    fn two_captures_in_the_same_second_keep_both_files() {
        let dir = app_test_path("same-second");
        let _ = std::fs::remove_dir_all(&dir);
        let when = LocalTime {
            year: 2026,
            month: 10,
            day: 25,
            hour: 2,
            minute: 30,
            second: 0,
        };
        let target = SaveTarget::Auto {
            folder: dir.clone(),
            name: file_name(Kind::Screenshot, when, "png"),
        };
        let saved = |px: [u8; 4]| {
            let picture = SavePicture::Encode(Arc::new(filled(4, 4, px)), ImageFormat::Png);
            match save(picture, &target, None, |_, _, _| {}) {
                SaveOutcome::Saved(path) => path,
                other => panic!("not saved: {other:?}"),
            }
        };
        let first = saved([255, 0, 0, 255]);
        let before = std::fs::read(&first).unwrap();
        let second = saved([0, 0, 255, 255]);
        assert_eq!(
            second.file_name().unwrap(),
            "Screenshot 2026-10-25 023000 (2).png"
        );
        assert_eq!(std::fs::read(&first).unwrap(), before, "the first is kept");
        assert_ne!(std::fs::read(&second).unwrap(), before);
        // A recording's file: Core takes the name with an empty file, and the helper writes
        // there.
        let clip = crate::record_flow::clip_path(&dir, when);
        assert_eq!(
            std::fs::metadata(&clip).unwrap().len(),
            0,
            "the name is taken"
        );
        std::fs::write(&clip, b"first clip").unwrap();
        let next = crate::record_flow::clip_path(&dir, when);
        assert_eq!(
            next.file_name().unwrap(),
            "Screen Recording 2026-10-25 023000 (2).mp4"
        );
        assert_eq!(std::fs::read(&clip).unwrap(), b"first clip");
        // A name taken and not written yet is held too: the next recording passes it by.
        let third = crate::record_flow::clip_path(&dir, when);
        assert_eq!(
            third.file_name().unwrap(),
            "Screen Recording 2026-10-25 023000 (3).mp4"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pin_saved_as_jpeg_finishes_without_another_ui_turn() {
        let dir = scratch_dir("pin-save-jpeg");
        let mut app = headless_app(&dir);
        let path = dir.join("pin.jpg");
        let picture = filled(17, 19, [10, 200, 30, 255]);
        let png = Arc::new(snip_output::encode_png(&picture));
        app.save_pin_to(
            PinId(1),
            png,
            path.clone(),
            ImageFormat::Jpg,
            Rect::default(),
        );
        assert!(app.has_unsaved_picture(), "the pin itself is already gone");
        assert!(finish_saves_for_session_end(Duration::from_secs(5)));
        assert_eq!(
            std::fs::read(path).unwrap(),
            snip_output::encode_for_file(&picture, ImageFormat::Jpg)
        );
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_pin_as_png_writes_the_same_bytes_as_decoding_and_encoding_again() {
        let dir = app_test_path("pin-save");
        let mut app = headless_app(&dir);
        let path = dir.join("pin.png");
        let mut picture = filled(17, 19, [10, 200, 30, 255]);
        for pixel in [[20, 10, 50, 255], [3, 5, 37, 83]] {
            picture.bgra[4..8].copy_from_slice(&pixel);
            let png = Arc::new(snip_output::encode_png(&picture));
            let decoded = snip_output::encode::decode_png(&png).unwrap();
            let expected = snip_output::encode_for_file(&decoded, ImageFormat::Png);
            app.save_pin_to(
                PinId(1),
                png,
                path.clone(),
                ImageFormat::Png,
                Rect::default(),
            );
            // The save worker finishes queued writes on drop, without a UI turn.
            drop(app.saver.take());
            assert_eq!(std::fs::read(&path).unwrap(), expected);
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C3 (a): a pinned capture's PNG auto-save hands the pin the very bytes it writes,
    /// once, so the pin encodes nothing of its own; a JPEG save hands it nothing (the pin
    /// then encodes its PNG itself).
    #[test]
    fn a_pinned_png_save_gives_the_pin_its_bytes() {
        let dir = app_test_path("pin-png");
        let _ = std::fs::remove_dir_all(&dir);
        let picture = Arc::new(filled(5, 3, [10, 200, 30, 255]));
        let pin = PinId(4);
        let job = |format| {
            let name = file_name(Kind::Screenshot, local_now(), extension(format));
            pinned_save_job(9, Arc::clone(&picture), dir.clone(), name, format, pin)
        };
        let mut given = Vec::new();
        let png = job(ImageFormat::Png);
        let outcome = save(png.picture, &png.target, png.pin, |to, png, _| {
            given.push((to, png))
        });
        let SaveOutcome::Saved(path) = outcome else {
            panic!("not saved: {outcome:?}");
        };
        assert_eq!(given.len(), 1, "one PNG, handed over once");
        assert_eq!(given[0].0, pin);
        assert_eq!(*given[0].1, std::fs::read(&path).unwrap());
        let jpg = job(ImageFormat::Jpg);
        assert_eq!(jpg.pin, None);
        assert!(matches!(
            save(jpg.picture, &jpg.target, jpg.pin, |_, _, _| panic!(
                "a JPEG is no pin's PNG"
            )),
            SaveOutcome::Saved(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn app_with_recording_peer(
        dir: &Path,
        tag: &str,
    ) -> (
        App,
        snip_ipc::Server,
        mpsc::Receiver<snip_ipc::VideoRequest>,
    ) {
        use snip_ipc::{RecState, VideoReply, VideoRequest};
        let mut options = Options::headless(Box::new(Values::default()));
        options.core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-{tag}", std::process::id());
        let (sent, asked) = mpsc::channel();
        let helper = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&options.core_pipe),
            move |r| {
                let _ = sent.send(r);
                VideoReply::State {
                    state: RecState::Idle,
                }
            },
        )
        .unwrap();
        let app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(asked.recv_timeout(wait), Ok(VideoRequest::Report));
        (app, helper, asked)
    }

    #[test]
    fn an_existing_alt_print_screen_shortcut_still_stops_a_recording() {
        use snip_ipc::{MicState, RecState, VideoRequest};
        let snip_win::Decision::SwallowAndTrigger(trigger) = alt_print_screen("extra_record", true)
        else {
            panic!("the recording shortcut must reach Core");
        };
        assert_eq!(trigger, Trigger::Record);
        let dir = app_test_path("alt-print-stop");
        let (mut app, _helper, asked) = app_with_recording_peer(&dir, "alt-print-stop");
        app.on_recording_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::On,
        });
        app.on_trigger_from(trigger, Some(Instant::now()));
        assert_eq!(
            asked.recv_timeout(Duration::from_secs(5)),
            Ok(VideoRequest::Stop)
        );
        app.on_recording_state(RecState::Idle);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paused_record_link_neither_stops_a_recording_nor_shows_a_toast() {
        use snip_ipc::{MicState, RecState, VideoRequest};
        let dir = app_test_path("link-paused");
        let (mut app, _helper, asked) = app_with_recording_peer(&dir, "paused");
        let wait = Duration::from_secs(5);
        let link = Command::Link(ClipRequest {
            kind: ClipKind::Recording,
            shortcut: Some(snip_settings::Shortcuts::default().record),
            mode: None,
            delay_seconds: 0,
        });
        app.on_command(Command::Pause);
        app.settings.recording.enabled = false;
        app.on_command(link.clone());
        app.settings.recording.enabled = true;
        app.on_recording_state(RecState::Recording {
            elapsed_ms: 1000,
            mic: MicState::On,
        });
        app.on_command(link.clone());
        app.on_trigger(Trigger::Record); // Already queued when Pause released the keys.
        // The helper sees requests in order. Only the link after Resume can stop it.
        app.recorder.send(VideoRequest::Report);
        app.on_command(Command::Resume);
        app.on_command(link);
        let got = [asked.recv_timeout(wait), asked.recv_timeout(wait)];
        app.on_recording_state(RecState::Idle);
        assert_eq!(got, [Ok(VideoRequest::Report), Ok(VideoRequest::Stop)]);
        assert!(app.toasts_said.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Win+Shift+R over an administrator window, through Windows'
    /// `ms-screenclip:` link, with recording off says why nothing happens, as a Record
    /// request does. Headless: the toast is only asked for.
    #[test]
    fn a_record_link_with_recording_off_says_recording_is_off() {
        let dir = app_test_path("link-record-off");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.toml"),
            "[recording]
enabled = false
",
        )
        .unwrap();
        let mut app = headless_app(&dir);
        let link = ClipRequest {
            kind: ClipKind::Recording,
            shortcut: Some(snip_settings::Shortcuts::default().record),
            mode: None,
            delay_seconds: 0,
        };
        app.on_link(link, Instant::now());
        assert_eq!(app.toasts_said, [RECORDING_OFF]);
        assert_eq!(app.captures_started(), 0);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings changed while the overlay is open wait for
    /// the capture's end, and nothing is torn down under it. Core has its keys (one extra
    /// key, on a combination nobody uses; no keyboard hook) and its windows; the overlay is
    /// kept hidden ([`Overlay::hide_for_tests`]) and shown over a grey picture: nothing
    /// shows and nothing is captured.
    #[test]
    fn change_during_capture_is_deferred() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
            VK_ESCAPE,
        };
        // Keys of this test's own: a registered key is the whole session's, and nextest runs
        // `settings_apply`'s tests (Ctrl+Alt+Shift with F13 to F19) beside it.
        const BEFORE: &str = "Ctrl+Alt+Shift+F20";
        const AFTER: &str = "Ctrl+Alt+Shift+F21";
        // Whether some program (Core, here) holds the Ctrl+Alt+Shift key `text`.
        let held = |text: &str| {
            let key: Shortcut = text.parse().unwrap();
            let vk = u32::from(key.key.vk().unwrap());
            let mods = MOD_NOREPEAT | MOD_CONTROL | MOD_ALT | MOD_SHIFT;
            // SAFETY: no window: the hotkey belongs to this thread, which lets it go at once.
            let free = unsafe { RegisterHotKey(None, 0x5A03, mods, vk) }.is_ok();
            if free {
                // SAFETY: registered just above, on this thread.
                let _ = unsafe { UnregisterHotKey(None, 0x5A03) };
            }
            !free
        };
        let file = |key: &str, preview: u8| {
            format!(
                "[general]
start_at_sign_in = false
first_run_done = true
[shortcuts]
take_screenshot_key = false
take_record_key = false
take_print_screen = false
take_window_key = false
take_text_key = false
take_picker_key = false
extra_screenshot = \"{key}\"
[screenshots]
preview_seconds = {preview}
"
            )
        };
        let dir = app_test_path("deferred");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, file(BEFORE, 4)).unwrap();
        let options = Options {
            keys: true,
            ..overlay_options()
        };
        let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
        // A locked PC or a sleeping display sends notices that close an open overlay, at
        // any time during the test: they are not what it is about.
        app.ignore_system_closes = true;
        app.run_pending();
        let registered = app.key_registrations();
        assert!(held(BEFORE) && !held(AFTER));

        // The overlay opens, as the settings say (so it closes with no choice to write).
        let mode = mode_from_name(app.settings.screenshots.mode);
        let quick_markup = app.settings.screenshots.quick_markup;
        let overlay = app.overlay.as_mut().unwrap();
        overlay.hide_for_tests();
        let (bounds, layout) = single_monitor_layout();
        let mut grey = Bitmap::new(bounds.size());
        grey.bgra.fill(0x80);
        let device = overlay.device().unwrap();
        let frozen = Frozen::from_pictures(&device, &layout, &[grey]).unwrap();
        overlay
            .show(frozen, Vec::new(), mode, quick_markup)
            .unwrap();
        assert!(overlay.is_open());

        // The settings window saves a new key and preview time meanwhile.
        std::fs::write(&path, file(AFTER, 9)).unwrap();
        let new = snip_settings::parse(&file(AFTER, 9)).unwrap();
        let applied = app.apply(new.clone());
        assert!(applied.deferred);
        assert_eq!(app.last_applied(), &applied);
        assert!(app.overlay().unwrap().is_open(), "the capture goes on");
        assert_eq!(app.settings().screenshots.preview_seconds, 4);
        assert_eq!(app.key_registrations(), registered, "no key was touched");
        assert!(held(BEFORE) && !held(AFTER));
        app.run_pending();
        assert_eq!(app.settings().screenshots.preview_seconds, 4);

        // Esc ends the capture: the settings apply.
        let overlay = app.overlay.as_mut().unwrap();
        assert!(overlay.press_for_tests(VK_ESCAPE.0));
        app.run_pending();
        assert!(!app.overlay().unwrap().is_open());
        assert_eq!(app.settings(), &new);
        assert!(!app.last_applied().deferred);
        assert_eq!(app.key_registrations(), registered + 1);
        assert!(held(AFTER) && !held(BEFORE));
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The capture bar offers the Snip and Record switch only while
    /// recording is on, read at each capture: turned on while Core runs, the next capture
    /// has it. Core has its windows (no keys); the overlay is kept hidden
    /// ([`Overlay::hide_for_tests`]) and shown over a grey picture: nothing shows and
    /// nothing is captured.
    #[test]
    fn the_capture_bar_offers_the_record_switch_only_with_recording_on() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
        let dir = app_test_path("record-switch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let off = "[general]
start_at_sign_in = false
first_run_done = true
                   [recording]
enabled = false
";
        std::fs::write(&path, off).unwrap();
        let options = overlay_options();
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.overlay.as_mut().unwrap().hide_for_tests();
        let (bounds, layout) = single_monitor_layout();
        // A Record trigger's capture (Win+Shift+R, the tray, `facet.exe record`), offered
        // the switch as `App::capture` does; the switch it shows, then Esc.
        let switch = |app: &mut App| {
            let overlay = app.overlay.as_mut().unwrap();
            offer_video(overlay, &app.settings, Start::Record(None));
            let mut grey = Bitmap::new(bounds.size());
            grey.bgra.fill(0x80);
            let device = overlay.device().unwrap();
            let frozen = Frozen::from_pictures(&device, &layout, &[grey]).unwrap();
            overlay
                .show(frozen, Vec::new(), Mode::Rectangle, false)
                .unwrap();
            assert!(overlay.is_open());
            let switch = overlay.video_switch_for_tests();
            assert!(overlay.press_for_tests(VK_ESCAPE.0));
            app.run_pending();
            assert!(!app.overlay().unwrap().is_open());
            switch
        };
        assert_eq!(switch(&mut app), None, "recording off: no switch");
        let mut on = app.settings().clone();
        on.recording.enabled = true;
        assert!(!app.apply(on).deferred);
        assert_eq!(
            switch(&mut app),
            Some(true),
            "on: the switch, on its Record side"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_screen_game_freeze_disables_deferred_clean_capture() {
        use snip_win::NotificationState::{AcceptsNotifications, Busy, RunningD3dFullScreen};
        let mon = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let check = |state, covers_monitor| FullScreenCheck {
            state,
            monitor: Some(mon),
            covers_monitor,
            pointer_hidden: false,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(0x1234),
        };
        // Full-screen game/app: never defer live-screen WGC clean capture.
        assert!(!should_defer_clean(Some(&check(Busy, true))));
        assert!(!should_defer_clean(Some(&check(
            RunningD3dFullScreen,
            false
        ))));
        // Normal desktop or no check: deferred clean capture stays enabled.
        assert!(should_defer_clean(Some(&check(AcceptsNotifications, true))));
        assert!(should_defer_clean(Some(&check(Busy, false))));
        assert!(should_defer_clean(None));
    }

    #[test]
    fn the_window_list_is_asked_at_the_key_press_only_where_zones_may_show() {
        use RectangleZones::{Off, Parts, Windows};
        let (rectangle, window) = (Mode::Rectangle, Mode::Window);
        // The overlay in the remembered or saved mode, Snip and Record side.
        assert!(lists_windows_ahead(
            Start::Overlay(None),
            None,
            rectangle,
            Parts
        ));
        assert!(lists_windows_ahead(
            Start::Record(None),
            None,
            rectangle,
            Windows
        ));
        assert!(lists_windows_ahead(
            Start::Overlay(None),
            None,
            Mode::Freeform,
            Parts
        ));
        // The mode asked for wins over the remembered one, which wins over the saved one.
        assert!(lists_windows_ahead(
            Start::Overlay(Some(ModeName::Rectangle)),
            Some(window),
            window,
            Parts
        ));
        assert!(lists_windows_ahead(
            Start::Overlay(None),
            Some(rectangle),
            window,
            Parts
        ));
        // Window mode lists its own windows before it shows.
        assert!(!lists_windows_ahead(
            Start::Overlay(Some(ModeName::Window)),
            None,
            rectangle,
            Parts
        ));
        assert!(!lists_windows_ahead(
            Start::Overlay(None),
            Some(window),
            rectangle,
            Parts
        ));
        assert!(!lists_windows_ahead(
            Start::Record(None),
            None,
            window,
            Parts
        ));
        assert!(!lists_windows_ahead(
            Start::Overlay(None),
            None,
            rectangle,
            Off
        ));
        for start in [
            Start::Instant(InstantRequest::new(None, 1)),
            Start::Instant(InstantRequest::new(Some(1), 1)),
            Start::TextExtractor,
            Start::ColorPicker,
        ] {
            assert!(!lists_windows_ahead(start, None, rectangle, Parts));
        }
    }

    #[test]
    fn no_destination_means_a_copy_only_toast() {
        assert_eq!(
            capture_toast(None, CaptureOutput::Image, false),
            ToastSays::Copied
        );
        assert_eq!(
            [
                capture_toast(Some(InstantKind::Window), CaptureOutput::Image, false),
                capture_toast(Some(InstantKind::FullScreen), CaptureOutput::Image, false),
            ],
            [ToastSays::WindowCopied, ToastSays::Copied]
        );
    }

    fn disk_full() -> SaveOutcome {
        SaveOutcome::NeedsOtherFolder {
            kind: SaveFailure::DiskFull,
            reason: "disk full".into(),
            stage: snip_output::SaveStage::Write,
            code: None,
        }
    }

    /// Drive real readback, copy replies and card delivery. The test takes each save
    /// job off the queue and decides when the worker or Windows answers.
    struct SaveProbe {
        app: App,
        renderer: Renderer,
        jobs: Receiver<(SaveJob, CountedWork)>,
        notices: Receiver<Notice>,
        withdrawn: Receiver<u64>,
        toasts: Receiver<ToastSays>,
        cards: Receiver<(u64, PreviewNote)>,
        dir: PathBuf,
    }

    impl SaveProbe {
        fn new() -> Self {
            struct Inbox(Sender<Notice>, Sender<u64>);
            impl Notifier for Inbox {
                fn available(&self) -> bool {
                    true
                }
                fn show(&mut self, n: Notice) {
                    self.0.send(n).unwrap();
                }
                fn withdraw(&mut self, id: u64) {
                    self.1.send(id).unwrap();
                }
            }
            let dir = scratch_dir("save-probe");
            let mut app = headless_app(&dir);
            app.settings.screenshots = Screenshots {
                auto_save: true,
                folder: dir.to_string_lossy().into_owned(),
                sound: false,
                notification: Notification::Windows,
                ..screenshots(false, true)
            };
            app.copy_image = Box::new(|_, _, reply| {
                reply.send(Ok(()), Default::default());
                Default::default()
            });
            let (send, jobs) = mpsc::channel();
            app.saver = Some(SaveWorker {
                under_way: Arc::default(),
                jobs: Some(send),
                thread: None,
            });
            let (send, notices) = mpsc::channel();
            let (withdraw, withdrawn) = mpsc::channel();
            app.notifier = Some(Box::new(Inbox(send, withdraw)));
            let (send, cards) = mpsc::channel();
            app.test_cards = Some(send);
            let (send, toasts) = mpsc::channel();
            app.test_toast = Some(send);
            app.test_save_elsewhere = Some(dir.join("elsewhere.png"));
            Self {
                app,
                renderer: Renderer::new(snip_render::Backend::Software).unwrap(),
                jobs,
                notices,
                withdrawn,
                toasts,
                cards,
                dir,
            }
        }

        fn copy(&mut self, id: u64) -> std::sync::Weak<Bitmap> {
            self.deliver(id, CaptureOutput::Image, false)
        }

        fn deliver(
            &mut self,
            id: u64,
            output: CaptureOutput,
            pin: bool,
        ) -> std::sync::Weak<Bitmap> {
            if pin {
                self.app.pin_delivery = Some(PinId(id));
            } else if output == CaptureOutput::Image {
                self.app.instant_delivery = Some(InstantRequest::new(Some(23), id as u32));
            }
            self.start_copy(id, output);
            assert_eq!(
                self.app.stage,
                if pin {
                    Stage::Idle
                } else {
                    Stage::Answered(id, true)
                }
            );
            let job = self.jobs.try_recv().unwrap().0;
            assert_eq!(job.capture, id);
            let SavePicture::Encode(bitmap, _) = job.picture else {
                panic!("expected an automatic bitmap save");
            };
            self.app.show_waiting();
            self.app.show_waiting();
            Arc::downgrade(&bitmap)
        }

        fn start_copy(&mut self, id: u64, output: CaptureOutput) {
            let layout = Layout::new(vec![monitor(1, 0, 32, 24)]).unwrap();
            let picture = filled(32, 24, [id as u8, 20, 30, 255]);
            let frozen =
                Frozen::from_pictures(&self.renderer.device(), &layout, &[picture]).unwrap();
            self.app.deliver(
                Region::Rect(layout.virtual_bounds()),
                None,
                output,
                CaptureSource {
                    parts: None,
                    frozen,
                    read: None,
                    attempt: Some(id),
                },
                true,
                true,
            );
            self.app.poll_reading(true);
            self.app.run_pending();
        }

        fn expect_first_error(&mut self) {
            self.app.show_waiting();
            self.app.show_waiting();
            assert!(
                matches!(
                    self.cards.try_recv(),
                    Ok((
                        1,
                        PreviewNote::SaveFailed {
                            kind: SaveFailure::DiskFull,
                            ..
                        }
                    ))
                ),
                "capture 1 needs its own Save elsewhere card"
            );
            self.expect_no_more();
        }

        fn expect_no_more(&mut self) {
            self.app.show_waiting();
            assert!(self.cards.try_recv().is_err());
            assert!(self.notices.try_recv().is_err());
            assert!(self.app.toasts_said.is_empty());
        }
    }

    impl Drop for SaveProbe {
        fn drop(&mut self) {
            self.app.shutdown();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn recover_after_second_copy(returned: bool) {
        let mut p = SaveProbe::new();
        let first = p.copy(1);
        let notice = returned.then(|| {
            p.app.on_saved(1, disk_full());
            p.app.show_waiting();
            let n = p.notices.try_recv().unwrap();
            assert!(matches!(n.note, PreviewNote::SaveFailed { .. }));
            n
        });
        let second = p.copy(2);
        if let Some(n) = notice {
            p.app.on_notification_returned(n);
        } else {
            p.app.on_saved(1, disk_full());
        }
        p.expect_first_error();
        assert_eq!(p.app.last.as_ref().unwrap().id, 2);
        p.app.on_saved(2, SaveOutcome::Saved(p.dir.join("two.png")));
        assert!(second.upgrade().is_none());
        assert!(p.app.has_unsaved_picture());
        p.app.on_preview(1, PreviewAction::SaveElsewhere);
        let job = p.jobs.try_recv().unwrap().0;
        assert_eq!(job.capture, 1);
        assert!(matches!(job.target, SaveTarget::Exact(_)));
        let outcome = save(job.picture, &job.target, None, |_, _, _| unreachable!());
        let path = p.dir.join("elsewhere.png");
        assert_eq!(outcome, SaveOutcome::Saved(path.clone()));
        let saved = snip_output::encode::decode_png(&std::fs::read(path).unwrap()).unwrap();
        assert!(saved == *first.upgrade().unwrap());
        p.app.on_saved(1, outcome);
        p.expect_no_more();
        assert!(first.upgrade().is_none());
        assert!(!p.app.has_unsaved_picture());
    }

    #[test]
    fn a_late_save_failure_offers_the_first_picture_after_a_second_copy() {
        recover_after_second_copy(false);
    }

    #[test]
    fn save_as_callers_never_replace_a_late_arrival_at_a_free_name() {
        // 1. Quick markup Save as: refuses late arrival, enters recovery with a clear reason,
        // lets the user pick another name, and still replaces a file confirmed as existing.
        {
            let mut p = SaveProbe::new();
            let chosen = p.dir.join("quick-markup.png");
            p.app.test_save_elsewhere = Some(chosen.clone());
            p.start_copy(1, CaptureOutput::SaveAs);
            let job = p.jobs.try_recv().unwrap().0;
            std::fs::write(&chosen, b"other quick").unwrap();
            let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
            assert!(
                matches!(
                    outcome,
                    SaveOutcome::NeedsOtherFolder {
                        kind: SaveFailure::AlreadyExists,
                        stage: snip_output::SaveStage::Replace,
                        ..
                    }
                ),
                "quick markup Save as must not replace a late arrival: {outcome:?}"
            );
            assert_eq!(std::fs::read(&chosen).unwrap(), b"other quick");
            p.app.on_saved(job.capture, outcome);
            p.app.show_waiting();
            p.app.show_waiting();
            let notice = p.notices.try_recv().unwrap();
            assert!(matches!(
                notice.note,
                PreviewNote::SaveFailed {
                    kind: SaveFailure::AlreadyExists,
                    ..
                }
            ));
            assert!(p.app.has_unsaved_picture());
            let other = p.dir.join("quick-other.png");
            p.app.test_save_elsewhere = Some(other.clone());
            p.app.on_preview(1, PreviewAction::SaveElsewhere);
            let retry = p.jobs.try_recv().unwrap().0;
            let retry_out = save(
                retry.picture,
                &retry.target,
                retry.pin,
                |_, _, _| unreachable!(),
            );
            assert_eq!(retry_out, SaveOutcome::Saved(other.clone()));
            p.app.on_saved(retry.capture, retry_out);
            assert!(!p.app.has_unsaved_picture());
            assert_eq!(std::fs::read(&chosen).unwrap(), b"other quick");
            // Confirmed overwrite of an existing file still replaces.
            p.app.test_save_elsewhere = Some(chosen.clone());
            p.start_copy(2, CaptureOutput::SaveAs);
            let overwrite = p.jobs.try_recv().unwrap().0;
            let over_out = save(
                overwrite.picture,
                &overwrite.target,
                overwrite.pin,
                |_, _, _| unreachable!(),
            );
            assert_eq!(over_out, SaveOutcome::Saved(chosen.clone()));
            assert_ne!(std::fs::read(&chosen).unwrap(), b"other quick");
        }
        // 2. Preview card "Save elsewhere": refuses late arrival, keeps recovery alive, and
        // still replaces a confirmed existing file.
        {
            let mut p = SaveProbe::new();
            let _first = p.copy(1);
            p.app.on_saved(1, disk_full());
            p.app.show_waiting();
            let _ = p.notices.try_recv();
            let chosen = p.dir.join("elsewhere-free.png");
            p.app.test_save_elsewhere = Some(chosen.clone());
            p.app.save_elsewhere(1);
            let job = p.jobs.try_recv().unwrap().0;
            std::fs::write(&chosen, b"other preview").unwrap();
            let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
            assert!(
                matches!(
                    outcome,
                    SaveOutcome::NeedsOtherFolder {
                        kind: SaveFailure::AlreadyExists,
                        stage: snip_output::SaveStage::Replace,
                        ..
                    }
                ),
                "preview Save elsewhere must not replace a late arrival: {outcome:?}"
            );
            assert_eq!(std::fs::read(&chosen).unwrap(), b"other preview");
            p.app.on_saved(job.capture, outcome);
            assert!(p.app.has_unsaved_picture());
            assert!(matches!(
                p.app.waiting.recovery.get(1).map(|f| &f.note),
                Some(PreviewNote::SaveFailed {
                    kind: SaveFailure::AlreadyExists,
                    ..
                })
            ));
            // Confirmed overwrite via Save elsewhere still replaces.
            p.app.test_save_elsewhere = Some(chosen.clone());
            p.app.save_elsewhere(1);
            let overwrite = p.jobs.try_recv().unwrap().0;
            let over_out = save(
                overwrite.picture,
                &overwrite.target,
                overwrite.pin,
                |_, _, _| unreachable!(),
            );
            assert_eq!(over_out, SaveOutcome::Saved(chosen.clone()));
            assert_ne!(std::fs::read(&chosen).unwrap(), b"other preview");
        }
        // 3. Pin "Save as": refuses late arrival, recovers unsaved pin with clear reason,
        // shows SAVE_EXISTS toast for an already-saved pin, and replaces confirmed file.
        {
            let mut p = SaveProbe::new();
            let chosen = p.dir.join("pin-free.png");
            let png = Arc::new(snip_output::encode_png(&filled(8, 8, [10, 20, 30, 255])));
            p.app.save_pin_to(
                PinId(1),
                Arc::clone(&png),
                chosen.clone(),
                ImageFormat::Png,
                Rect::default(),
            );
            let job = p.jobs.try_recv().unwrap().0;
            std::fs::write(&chosen, b"other pin").unwrap();
            let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
            assert!(
                matches!(
                    outcome,
                    SaveOutcome::NeedsOtherFolder {
                        kind: SaveFailure::AlreadyExists,
                        stage: snip_output::SaveStage::Replace,
                        ..
                    }
                ),
                "pin Save as must not replace a late arrival: {outcome:?}"
            );
            assert_eq!(std::fs::read(&chosen).unwrap(), b"other pin");
            p.app.on_saved(job.capture, outcome);
            assert!(p.app.has_unsaved_picture());
            assert!(matches!(
                p.app.waiting.recovery.pending.last().map(|f| &f.note),
                Some(PreviewNote::SaveFailed {
                    kind: SaveFailure::AlreadyExists,
                    ..
                })
            ));

            // Already-saved pin gets the clear exists toast rather than generic SAVE_FAILED.
            let chosen2 = p.dir.join("pin-free-2.png");
            p.app.save_pin_to(
                PinId(2),
                Arc::clone(&png),
                chosen2.clone(),
                ImageFormat::Png,
                Rect::default(),
            );
            p.app.pin_saves.last_mut().unwrap().1.saved = Some(p.dir.join("already.png"));
            let job2 = p.jobs.try_recv().unwrap().0;
            std::fs::write(&chosen2, b"other pin 2").unwrap();
            let outcome2 = save(
                job2.picture,
                &job2.target,
                job2.pin,
                |_, _, _| unreachable!(),
            );
            p.app.on_saved(job2.capture, outcome2);
            assert_eq!(
                p.toasts.try_recv().ok(),
                Some(ToastSays::Say(
                    snip_render::ToastKind::Problem,
                    crate::editor_window::SAVE_EXISTS,
                ))
            );

            // Confirmed overwrite on existing file still replaces.
            p.app.save_pin_to(
                PinId(3),
                png,
                chosen.clone(),
                ImageFormat::Png,
                Rect::default(),
            );
            let job3 = p.jobs.try_recv().unwrap().0;
            let outcome3 = save(
                job3.picture,
                &job3.target,
                job3.pin,
                |_, _, _| unreachable!(),
            );
            assert_eq!(outcome3, SaveOutcome::Saved(chosen.clone()));
            assert_ne!(std::fs::read(&chosen).unwrap(), b"other pin");
        }
    }

    #[test]
    fn a_returned_save_failure_offers_the_first_picture_after_a_second_copy() {
        recover_after_second_copy(true);
    }

    #[test]
    fn a_late_save_waits_for_a_newer_card_and_retries_until_dismissed() {
        let mut p = SaveProbe::new();
        let first = p.copy(1);
        p.app.settings.screenshots.notification = Notification::Card;
        p.app.settings.screenshots.preview = true;
        p.copy(2);
        assert_eq!(p.cards.try_recv().unwrap(), (2, PreviewNote::None));
        p.app.on_saved(1, disk_full());
        p.app.on_saved(2, SaveOutcome::Saved(p.dir.join("two.png")));
        p.expect_no_more();
        p.app.set_locked(true);
        p.app.on_preview(2, PreviewAction::Dismissed);
        p.expect_no_more();
        p.app.set_locked(false);
        p.expect_first_error();
        p.app.on_preview(1, PreviewAction::SaveElsewhere);
        assert_eq!(p.jobs.try_recv().unwrap().0.capture, 1);
        p.expect_no_more();
        p.app.on_saved(1, disk_full());
        p.expect_first_error();
        p.app.on_preview(1, PreviewAction::Dismissed);
        p.expect_no_more();
        assert!(first.upgrade().is_none());
        assert!(!p.app.has_unsaved_picture());
    }

    #[test]
    fn locked_save_failures_offer_one_card_at_a_time_newest_first() {
        let mut p = SaveProbe::new();
        let first = p.copy(1);
        let second = p.copy(2);
        p.copy(3);
        p.app.set_locked(true);
        p.app.on_saved(1, disk_full());
        p.app.on_saved(2, disk_full());
        p.app
            .on_saved(3, SaveOutcome::Saved(p.dir.join("three.png")));
        p.expect_no_more();
        p.app.set_locked(false);
        let (id, note) = p.cards.try_recv().unwrap();
        assert_eq!(id, 2);
        assert!(matches!(note, PreviewNote::SaveFailed { .. }));
        p.expect_no_more();
        p.app.on_preview(id, PreviewAction::Dismissed);
        assert!(second.upgrade().is_none());
        p.expect_first_error();
        p.app.on_preview(1, PreviewAction::Dismissed);
        assert!(first.upgrade().is_none());
        p.expect_no_more();
    }

    #[test]
    fn a_replaced_save_lets_go_on_success_or_warns_once_with_error_previews_off() {
        for success in [true, false] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.preview_errors = success;
            let first = p.copy(1);
            p.copy(2);
            if success {
                assert!(
                    first.upgrade().is_some(),
                    "still waiting for the first save"
                );
                p.app.on_saved(1, SaveOutcome::Saved(p.dir.join("one.png")));
            } else {
                p.app.on_saved(1, disk_full());
                assert!(first.upgrade().is_some());
                p.app.show_waiting();
                assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
                p.app.toasts_said.clear();
            }
            assert_eq!(first.upgrade().is_none(), success);
            p.expect_no_more();
        }
    }

    #[test]
    fn a_closed_capture_gets_its_status_once_and_only_the_requested_error_card() {
        for errors in [true, false] {
            for copy_first in [true, false] {
                let mut p = SaveProbe::new();
                p.app.settings.screenshots.preview_errors = errors;
                p.app.settings.screenshots.notification = Notification::Card;
                let mut last = capture(true);
                last.saving = true;
                p.app.last = Some(last);
                p.app.closed.push(closed(1, true));
                p.app.stage = Stage::Copying(1);
                if copy_first {
                    p.app
                        .on_copied(1, Ok(()), Instant::now(), Default::default());
                }
                p.app.on_saved(1, disk_full());
                if !copy_first {
                    p.app
                        .on_copied(1, Ok(()), Instant::now(), Default::default());
                }
                p.app.show_waiting();
                let status = if errors {
                    CLOSED_COPIED
                } else {
                    crate::editor_window::SAVE_FAILED
                };
                assert_eq!(p.app.toasts_said, [status]);
                p.app.toasts_said.clear();
                if errors {
                    p.expect_first_error();
                }
                p.expect_no_more();
            }
        }
    }

    #[test]
    fn a_game_save_failure_uses_windows_or_just_the_warning_toast() {
        for style in [Notification::Windows, Notification::Card] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.notification = style;
            p.copy(1);
            p.app.last.as_mut().unwrap().corner_card = false;
            p.app.on_saved(1, disk_full());
            p.app.show_waiting();
            if style == Notification::Windows {
                let notice = p.notices.try_recv().unwrap();
                assert!(matches!(notice.note, PreviewNote::SaveFailed { .. }));
            } else {
                p.app.show_waiting();
                assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
                p.app.toasts_said.clear();
            }
            p.expect_no_more();
        }
    }

    #[test]
    fn a_failed_save_without_error_previews_leaves_the_editor_and_copy_independent() {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview_errors = false;
        // The card opens only after the clipboard has answered. This editor is
        // hidden, as in the other headless editor tests.
        p.app.settings.screenshots.notification = Notification::Card;
        p.app.settings.screenshots.preview = true;
        let picture = p.copy(1);
        assert_eq!(p.cards.try_recv().unwrap(), (1, PreviewNote::None));
        p.app.on_preview(1, PreviewAction::Open);
        assert_eq!(p.app.editors[0].capture_id(), Some(1));
        p.app.on_saved(1, disk_full());
        assert!(p.app.last.is_none());
        assert!(picture.upgrade().is_some());
        assert!(
            p.app.editors[0].blocks_update(),
            "the editor is still untitled"
        );
        p.app.show_waiting();
        assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
        p.app.toasts_said.clear();
        p.app.toast_ended();
        p.expect_no_more();

        // For another capture the save can answer before the clipboard.
        let mut next = capture(true);
        next.id = 2;
        next.saving = true;
        p.app.last = Some(next);
        p.app.stage = Stage::Copying(2);
        p.app.on_saved(2, disk_full());
        assert!(p.app.last.is_none());
        p.expect_no_more();
        p.app
            .on_copied(2, Ok(()), Instant::now(), Default::default());
        assert_eq!(p.app.stage, Stage::Answered(2, true));
        p.app.show_waiting();
        assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
        p.app.toasts_said.clear();
        p.expect_no_more();
    }

    #[test]
    fn a_capture_replaces_the_clip_card_but_a_queued_clip_action_still_works() {
        let mut p = SaveProbe::new();
        let clip = p.dir.join("clip.mp4");
        std::fs::write(&clip, b"clip").unwrap();
        p.app.settings.recording.folder = p.dir.to_string_lossy().into_owned();
        p.app.clips.push_back((CLIP_IDS, clip.clone()));
        let (send, revealed) = mpsc::channel();
        p.app.reveal = Box::new(move |path| send.send(path.to_owned()).unwrap());
        p.app.show_clip_card(
            CLIP_IDS,
            ClipNotice::Saved {
                path: clip.clone(),
                thumbnail: None,
                warning: None,
            },
            true,
        );
        assert!(p.app.clip_card.is_some());
        p.app.settings.screenshots.notification = Notification::Card;
        p.app.settings.screenshots.preview = true;
        let picture = p.copy(1);
        assert_eq!(p.cards.try_recv().unwrap(), (1, PreviewNote::None));
        assert!(p.app.clip_card.is_none());
        p.app.on_clip_card(CLIP_IDS, PreviewAction::Folder);
        loop {
            if let Event::Call(f) = p.app.events.recv_timeout(Duration::from_secs(3)).unwrap() {
                f(&mut p.app);
                break;
            }
        }
        assert_eq!(revealed.try_recv().unwrap(), clip);
        p.app.on_saved(1, SaveOutcome::Saved(p.dir.join("one.png")));
        assert!(picture.upgrade().is_some());
        p.app.on_preview(1, PreviewAction::Dismissed);
        assert!(picture.upgrade().is_none());
        p.expect_no_more();
    }

    #[test]
    fn a_single_failed_instant_save_warns_once_with_or_without_previews() {
        for missing_folder in [false, true] {
            for (preview, errors) in [(false, true), (false, false), (true, true), (true, false)] {
                let mut p = SaveProbe::new();
                p.app.settings.screenshots.preview = preview;
                p.app.settings.screenshots.preview_errors = errors;
                p.app.settings.screenshots.notification = Notification::Card;
                if missing_folder {
                    let mut last = capture(true);
                    last.save_failed = Some((SaveFailure::FolderMissing, "no folder".into()));
                    p.app.last = Some(last);
                    p.app.show_preview();
                } else {
                    let id = p.app.next_capture;
                    p.copy(id);
                    assert_eq!(p.cards.try_recv().is_ok(), preview);
                    p.app.on_saved(id, disk_full());
                }
                p.app.show_waiting();
                if errors {
                    let (id, note) = p.cards.try_recv().unwrap();
                    assert!(matches!(note, PreviewNote::SaveFailed { .. }));
                    p.app.on_preview(id, PreviewAction::Dismissed);
                } else {
                    p.app.show_waiting();
                    assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
                    p.app.toasts_said.clear();
                    p.app.toast_ended();
                }
                p.expect_no_more();
            }
        }
    }

    #[test]
    fn alt_prt_scn_after_an_in_flight_full_screen_copy_keeps_its_own_answer() {
        let dir = app_test_path("instant-burst");
        let mut app = headless_app(&dir);
        app.settings.screenshots.auto_save = false;
        app.settings.screenshots.sound = false;
        app.settings.screenshots.copied_toast = true;
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        let screen = layout.virtual_bounds();
        let frame = Rect {
            left: 20,
            top: 40,
            right: 80,
            bottom: 60,
        };
        let (tx, rx) = mpsc::channel();
        app.copy_image = Box::new(move |image, ticket, reply| {
            tx.send((image, ticket, reply)).unwrap();
            Default::default()
        });
        let first = InstantRequest::new(None, 41);
        let second = InstantRequest::new(Some(23), 42);
        for (index, (area, request)) in [(screen, first), (frame, second)].into_iter().enumerate() {
            let picture = Bitmap::new(screen.size());
            let frozen = Frozen::from_pictures(&renderer.device(), &layout, &[picture]).unwrap();
            app.instant_delivery = Some(request);
            app.deliver(
                Region::Rect(area),
                None,
                CaptureOutput::Image,
                CaptureSource {
                    parts: None,
                    frozen,
                    read: None,
                    attempt: Some(index as u64 + 1),
                },
                true,
                true,
            );
            // Give the large readback its normal nonblocking turns. A forced wait
            // before the texture is ready would intentionally bypass the DIB tap.
            while app.reading.is_some() {
                app.poll_reading(false);
                std::thread::yield_now();
            }
            assert!(app.stage.holds_windows());
        }
        let (old, old_ticket, earlier) = rx.try_recv().unwrap();
        let (new, new_ticket, current) = rx.try_recv().unwrap();
        assert_ne!(old_ticket, new_ticket);
        assert_eq!((old_ticket, new_ticket), (first.ticket, second.ticket));
        assert!(
            matches!(old, CaptureImage::Dib(..)),
            "large capture uses the tap"
        );
        assert!(matches!(new, CaptureImage::Bitmap(b) if b.size == frame.size()));
        assert!(rx.try_recv().is_err());
        let id = current.capture;
        current.send(Ok(()), Default::default());
        earlier.send(Err(snip_output::ClipError::Newer), Default::default());
        app.run_pending();
        assert_eq!(app.stage, Stage::Answered(id, true));
        assert_eq!(app.waiting.toast, Some((frame, ToastSays::WindowCopied)));
        assert_eq!(app.last.as_ref().unwrap().copy, CopyEnd::Copied);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_file_copy_is_one_cropped_file_and_waits_for_the_clipboard() {
        use crate::record_flow::{Clipboard, TEMPORARY_KEPT, sweep_temporary};

        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        // Large enough for an ordinary copy to place a DIB ahead of the bitmap.
        let rect = Rect {
            left: 30,
            top: 20,
            right: 750,
            bottom: 560,
        };
        let mut screen = filled(800, 600, [0, 0, 0, 255]);
        for row in &mut screen.bgra.as_chunks_mut::<{ 800 * 4 }>().0[20..560] {
            row.as_chunks_mut::<4>().0[30..750].fill([17, 91, 123, 255]);
        }
        let expected = filled(720, 540, [17, 91, 123, 255]);
        for save in [false, true] {
            let dir = scratch_dir("copy-file");
            let mut app = headless_app(&dir);
            let shots = dir.join("shots");
            app.settings.screenshots.folder = shots.to_string_lossy().into_owned();
            app.settings.screenshots.auto_save = save;
            app.settings.screenshots.sound = false;
            app.settings.screenshots.copied_toast = true;
            app.copy_image = Box::new(|_, _, _| panic!("the clipboard must never get a picture"));
            let (placed, read) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let wait = Mutex::new(wait);
            Rc::get_mut(&mut app.png_copies).unwrap().place = Arc::new(move |paths, _| {
                placed
                    .send((paths.to_vec(), std::thread::current().id()))
                    .unwrap();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                Ok(())
            });
            let frozen =
                Frozen::from_pictures(&renderer.device(), &layout, std::slice::from_ref(&screen))
                    .unwrap();
            app.deliver(
                Region::Rect(rect),
                None,
                CaptureOutput::PngFile,
                frozen.into(),
                true,
                true,
            );
            app.poll_reading(true);
            let (paths, worker) = read.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_ne!(worker, std::thread::current().id());
            let [path] = paths.as_slice() else {
                panic!("expected exactly one file")
            };
            let folder = snip_ipc::temporary_recordings_folder(&app.data_dir);
            assert_eq!(path.parent(), Some(folder.as_path()));
            assert!(
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("Screenshot ")
            );
            assert_eq!(path.extension().unwrap(), "png");
            let bytes = std::fs::read(path).unwrap();
            assert!(snip_output::encode::decode_png(&bytes).unwrap() == expected);
            assert!(app.has_unsaved_picture());
            assert!(!finish_saves_for_session_end(Duration::ZERO));
            assert_eq!(app.next_waiting(), None);
            release.send(()).unwrap();
            app.png_copies.finish();
            app.saver = None;
            app.run_pending();
            assert!(finish_saves_for_session_end(Duration::ZERO));
            assert_eq!(app.next_waiting(), Some(Show::Toast));
            assert_eq!(
                app.waiting.toast,
                Some((
                    rect,
                    ToastSays::Say(snip_render::ToastKind::Done, "PNG file copied to clipboard")
                ))
            );
            assert_eq!(app.last.as_ref().unwrap().copy, CopyEnd::Copied);
            if save {
                let mut files = std::fs::read_dir(&shots).unwrap();
                let saved = files.next().unwrap().unwrap().path();
                assert!(files.next().is_none());
                assert!(
                    snip_output::encode::decode_png(&std::fs::read(&saved).unwrap()).unwrap()
                        == expected
                );
                std::fs::write(saved, b"a later edit").unwrap();
                assert_eq!(std::fs::read(path).unwrap(), bytes);
            } else {
                assert!(!shots.exists());
            }
            let later = std::time::SystemTime::now() + TEMPORARY_KEPT * 2;
            let sweep = |files: Vec<PathBuf>| {
                sweep_temporary(
                    &folder,
                    later,
                    &Clipboard {
                        number: &|| 1,
                        files: &|| Some(files.clone()),
                    },
                )
            };
            assert_eq!(sweep(paths.clone()), 0);
            assert!(path.is_file());
            assert_eq!(sweep(vec![]), 1);
            drop(app);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn png_file_copy_stops_before_writing_an_obsolete_picture() {
        let mut picture = Bitmap::new(snip_geometry::Size { w: 17, h: 31 });
        picture.bgra.fill(255);
        let input = SaveInput::Ready(Arc::new(picture.clone()));
        let fresh = png_copy_bytes(&input, || false).unwrap();
        assert_eq!(
            snip_output::encode::decode_png(&fresh),
            Some(picture.clone())
        );
        for lost_at in [1, 2] {
            let polls = Cell::new(0);
            let result = png_copy_bytes(&input, || {
                polls.set(polls.get() + 1);
                polls.get() >= lost_at
            });
            assert!(matches!(result, Err(snip_output::ClipError::Newer)));
            assert!(polls.get() >= lost_at);
            if lost_at == 1 {
                assert_eq!(polls.get(), 1);
            }
        }
    }

    #[test]
    fn png_file_copy_uses_the_cropped_rows_and_stops_for_a_newer_copy() {
        let crop = Rect {
            left: 7,
            top: 11,
            right: 520,
            bottom: 1166,
        };
        let strip = Rect {
            top: 154,
            bottom: 168,
            ..crop
        };
        let black = filled(strip.width(), strip.height(), [0, 0, 0, 255]);
        let base = Arc::new(filled(531, 1170, [40, 20, 10, 128]));
        let rows = snip_output::save::EditedPicture::new(base, crop, vec![(strip, black)]).unwrap();
        let expected = rows.bitmap().unwrap();
        let input = SaveInput::Rows(Arc::new(rows));
        let fresh = png_copy_bytes(&input, || false).unwrap();
        assert!(fresh == snip_output::encode::encode_png_fast(&expected, || false).unwrap());
        let polls = Cell::new(0);
        let stopped = png_copy_bytes(&input, || {
            polls.set(polls.get() + 1);
            polls.get() >= 3
        });
        assert!(matches!(stopped, Err(snip_output::ClipError::Newer)));
    }

    #[test]
    fn png_file_copy_publishes_only_the_flattened_pixels_and_the_original_ticket() {
        let dir = scratch_dir("png-flat");
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 80, 60)]).unwrap();
        let area = Rect {
            left: 10,
            top: 12,
            right: 70,
            bottom: 54,
        };
        let mut doc = Document::new(layout.virtual_bounds().size());
        doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: rf(12.0, 14.0, 26.0, 22.0),
        }));
        doc.add(snip_draw::Object::Stroke(snip_draw::Stroke {
            points: vec![
                snip_geometry::PointF { x: 39.0, y: 33.0 },
                snip_geometry::PointF { x: 47.0, y: 33.0 },
            ]
            .into(),
            color: snip_draw::Color {
                r: 220,
                g: 10,
                b: 62,
                a: 255,
            },
            width: 5.0,
            highlighter: false,
        }));
        // Changing only hidden pixels must leave even the encoded bytes identical.
        let mut bytes = vec![];
        for secret in [0, 41, 255] {
            let mut image = filled(80, 60, [243, 244, 245, 255]);
            image.bgra[4 * (17 * 80 + 18)] = secret;
            image.bgra[0] = secret;
            let frozen = Frozen::from_pictures(&renderer.device(), &layout, &[image]).unwrap();
            let flat = flatten_frozen(&renderer, &frozen, &doc, &Region::Rect(area))
                .unwrap()
                .bitmap;
            assert_eq!(flat.size, area.size());
            assert_eq!(flat.pixel(33, 21), Some([62, 10, 220, 255]));
            let ticket = snip_output::ClipTicket::now();
            let (placed, receive) = mpsc::channel();
            place_png(
                &dir,
                None,
                SaveInput::Ready(Arc::new(flat.clone())),
                ticket,
                &move |paths, asked| {
                    assert_eq!(ticket, asked);
                    placed.send(std::fs::read(&paths[0]).unwrap()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            let encoded = receive.try_recv().unwrap();
            assert!(snip_output::encode::decode_png(&encoded).unwrap() == flat);
            bytes.push(encoded);
        }
        assert!(bytes.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_png_copy_keeps_replacement_file() {
        let dir = scratch_dir("png-replacement");
        let path = dir.join("Design.png");
        let moved = dir.join("Design.moved");
        let mut bitmap = snip_geometry::Bitmap::new(snip_geometry::Size { w: 12, h: 6 });
        bitmap.bgra.fill(255);
        let result = place_png(
            &dir,
            Some("Design.jpg"),
            SaveInput::Ready(Arc::new(bitmap)),
            snip_output::ClipTicket::at_sequence(42),
            &move |files, _| {
                assert_eq!(files[0], path);
                std::fs::rename(&files[0], files[0].with_extension("moved")).unwrap();
                std::fs::write(&files[0], b"replacement").unwrap();
                Err(snip_output::ClipError::Busy)
            },
        );
        assert!(matches!(result, Err(snip_output::ClipError::Busy)));
        let moved_exists = moved.exists();
        let replacement = std::fs::read(dir.join("Design.png")).ok();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(moved_exists);
        assert_eq!(replacement.as_deref(), Some(b"replacement".as_slice()));
    }

    #[test]
    fn failed_png_copy_and_pin_drag_clean_own_file_but_keep_replacements() {
        let dir = scratch_dir("png-drag-identity");
        let mut bitmap = snip_geometry::Bitmap::new(snip_geometry::Size { w: 8, h: 4 });
        bitmap.bgra.fill(200);
        // Untouched file is removed when copy fails.
        let (sent, created) = mpsc::channel();
        let failed = place_png(
            &dir,
            Some("Clean.jpg"),
            SaveInput::Ready(Arc::new(bitmap)),
            snip_output::ClipTicket::at_sequence(43),
            &move |files, _| {
                sent.send(files[0].clone()).unwrap();
                Err(snip_output::ClipError::Busy)
            },
        );
        assert!(matches!(failed, Err(snip_output::ClipError::Busy)));
        assert!(!created.try_recv().unwrap().exists());

        // Cancelled and failed pin drags never delete a replacement file.
        for outcome in [Ok(false), Err("cancelled")] {
            let sub = dir.join(if outcome.is_ok() { "cancel" } else { "error" });
            let moved = sub.join("Pin.moved");
            let mut dragged = None;
            let result = drag_png(&sub, Some("Pin.jpg"), b"png-bytes", |path| {
                dragged = Some(path.to_path_buf());
                std::fs::rename(path, &moved).unwrap();
                std::fs::write(path, b"replacement").unwrap();
                outcome
            })
            .unwrap();
            assert_eq!(result, outcome);
            assert_eq!(std::fs::read(&moved).unwrap(), b"png-bytes");
            assert_eq!(std::fs::read(dragged.unwrap()).unwrap(), b"replacement");
        }

        // Untouched cancelled pin drag removes its own file; dropped drag keeps it.
        let mut cancelled_path = None;
        assert_eq!(
            drag_png(&dir, Some("Gone.jpg"), b"temp", |path| {
                cancelled_path = Some(path.to_path_buf());
                Ok::<bool, ()>(false)
            })
            .unwrap(),
            Ok(false)
        );
        assert!(!cancelled_path.unwrap().exists());

        let mut dropped_path = None;
        assert_eq!(
            drag_png(&dir, Some("Kept.jpg"), b"kept", |path| {
                dropped_path = Some(path.to_path_buf());
                Ok::<bool, ()>(true)
            })
            .unwrap(),
            Ok(true)
        );
        assert_eq!(std::fs::read(dropped_path.unwrap()).unwrap(), b"kept");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_file_copy_counts_even_while_waiting_for_the_editor_pixels() {
        let dir = scratch_dir("png-rows");
        let mut copies = PngCopies::new(&dir);
        let ticket = snip_output::ClipTicket::at_sequence(42);
        let (placed, read) = mpsc::channel();
        copies.place = Arc::new(move |paths, asked| {
            assert_eq!(paths[0].file_name().unwrap(), "Città.png");
            assert_eq!(asked, ticket);
            placed.send(std::fs::read(&paths[0]).unwrap()).unwrap();
            Ok(())
        });
        let (reply, result) = mpsc::channel();
        let send = copies.request(
            Some(Arc::from("Città.jpg")),
            ticket,
            Box::new(move |answer| reply.send(answer).unwrap()),
        );
        assert!(!finish_saves_for_session_end(Duration::ZERO));
        assert!(read.try_recv().is_err());

        let picture = filled(5, 6, [128, 22, 14, 255]);
        let pixels = Arc::new(picture.clone());
        let build = std::thread::spawn(move || send(SaveInput::Ready(pixels)));
        copies.finish();
        build.join().unwrap();
        result.try_recv().unwrap().unwrap();
        assert!(snip_output::encode::decode_png(&read.try_recv().unwrap()).unwrap() == picture);
        assert!(finish_saves_for_session_end(Duration::ZERO));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn png_file_copy_from_a_closed_editor_still_counts_until_quit_drains_it() {
        let dir = scratch_dir("png-quit");
        let mut app = headless_app(&dir);
        assert!(!app.has_unsaved_picture());
        let (go, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let (completed, result) = mpsc::channel();
        let ticket = snip_output::ClipTicket::now();
        Rc::get_mut(&mut app.png_copies).unwrap().place = Arc::new(move |paths, asked| {
            assert_eq!(asked, ticket);
            assert!(paths[0].is_file());
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            Ok(())
        });
        let editor = Rc::clone(&app.png_copies);
        editor.copy(
            Arc::new(filled(5, 6, [128; 4])),
            ticket,
            Box::new(move |outcome| {
                completed.send(outcome).unwrap();
            }),
        );
        drop(editor);
        assert!(app.has_unsaved_picture());
        assert!(!finish_saves_for_session_end(Duration::ZERO));
        go.send(()).unwrap();
        app.shutdown();
        result.try_recv().unwrap().unwrap();
        assert!(finish_saves_for_session_end(Duration::ZERO));
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn png_file_copy_errors_never_fall_back_to_a_picture() {
        use snip_output::ClipError;
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let layout = Layout::new(vec![monitor(1, 0, 40, 30)]).unwrap();
        let rect = layout.virtual_bounds();
        for case in ["busy", "newer", "unknown", "write", "flatten", "read"] {
            let dir = scratch_dir("copy-file-errors");
            let mut app = headless_app(&dir);
            app.settings.screenshots.auto_save = false;
            app.settings.screenshots.sound = false;
            app.settings.screenshots.copied_toast = false;
            app.copy_image = Box::new(|_, _, _| panic!("no picture fallback"));
            let (placed, read) = mpsc::channel();
            let copies = Rc::get_mut(&mut app.png_copies).unwrap();
            copies.place = Arc::new(move |paths, _| {
                placed.send(paths[0].clone()).unwrap();
                Err(match case {
                    "busy" => ClipError::Busy,
                    "newer" => ClipError::Newer,
                    "unknown" => ClipError::Unknown,
                    _ => panic!("no clipboard call expected"),
                })
            });
            if case == "write" {
                copies.folder = dir.join("blocked");
                std::fs::write(&copies.folder, b"not a directory").unwrap();
            }
            // No renderer on a headless overlay. Even a partially drawn picture must stay put.
            app.fail_read = case == "read";
            let drawing = (case == "flatten").then(|| blur_doc(rf(0.0, 0.0, 5.0, 5.0)));
            let frozen =
                Frozen::from_pictures(&renderer.device(), &layout, &[filled(40, 30, [100; 4])])
                    .unwrap();
            app.deliver(
                Region::Rect(rect),
                drawing,
                CaptureOutput::PngFile,
                frozen.into(),
                true,
                true,
            );
            app.poll_reading(true);
            app.png_copies.finish();
            app.run_pending();
            if matches!(case, "write" | "flatten" | "read") {
                assert!(read.try_recv().is_err());
            } else {
                assert_eq!(read.try_recv().unwrap().exists(), case == "unknown");
            }
            if case == "newer" {
                assert!(app.waiting.toast.is_none());
            } else {
                assert_eq!(
                    app.waiting.toast,
                    Some((rect, copy_failed_toast())),
                    "{case}"
                );
            }
            drop(app);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    fn record_small_copies(app: &mut App) -> Arc<Mutex<Vec<Arc<Bitmap>>>> {
        let copies = Arc::new(Mutex::new(Vec::new()));
        let target = Arc::clone(&copies);
        app.copy_image = Box::new(move |image, _, reply| {
            let CaptureImage::Bitmap(bitmap) = image else {
                panic!("unexpected early DIB for a small capture");
            };
            target.lock().unwrap().push(bitmap);
            reply.send(Ok(()), Default::default());
            Default::default()
        });
        copies
    }

    #[test]
    fn alt_prt_scn_delivers_cropped_window_with_auto_save_off_and_on() {
        for auto_save in [false, true] {
            let tag = if auto_save {
                "alt-prtscn-save-on"
            } else {
                "alt-prtscn-save-off"
            };
            let dir = app_test_path(tag);
            let _ = std::fs::remove_dir_all(&dir);
            let save_dir = dir.join("shots");
            std::fs::create_dir_all(&save_dir).unwrap();

            let mut app = app_with_hidden_overlay(&dir);
            app.settings.screenshots.auto_save = auto_save;
            app.settings.screenshots.folder = save_dir.to_string_lossy().into_owned();
            app.settings.screenshots.sound = false;
            app.settings.screenshots.copied_toast = true;
            app.settings.screenshots.preview = true;

            let copied = record_small_copies(&mut app);

            // Synthetic desktop (800x600) with a distinct colour inside the active window's
            // visible frame (100..340 x 80..260), plus a small top-most window overlapping it
            // (150..200 x 100..140) that must appear in the captured pixels.
            let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
            let mut screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
            for y in 0..600usize {
                for x in 0..800usize {
                    let px = if (150..200).contains(&x) && (100..140).contains(&y) {
                        [0x10, 0x20, 0xF0, 0xFF] // overlapping window on top
                    } else if (100..340).contains(&x) && (80..260).contains(&y) {
                        [0xE0, 0x80, 0x20, 0xFF] // active window
                    } else {
                        [0x11, 0x11, 0x11, 0xFF] // desktop behind
                    };
                    let i = (y * 800 + x) * 4;
                    screen.bgra[i..i + 4].copy_from_slice(&px);
                }
            }
            let freeze_layout = layout.clone();
            let freeze_screen = screen.clone();
            app.freeze = Box::new(move |device, _, _, _| {
                Frozen::from_pictures(device, &freeze_layout, std::slice::from_ref(&freeze_screen))
            });
            app.active_window_frame = |hwnd| {
                assert_eq!(hwnd, 0x4242);
                Some(Rect {
                    left: 100,
                    top: 80,
                    right: 340,
                    bottom: 260,
                })
            };
            // Arm the old Windows copy watch first to verify Facet's own capture disarms it
            // so the old toast can never fire twice.
            app.window_copy.arm(
                Instant::now(),
                Rect {
                    left: 0,
                    top: 0,
                    right: 100,
                    bottom: 100,
                },
            );

            app.on_instant_capture(InstantRequest::new(Some(0x4242), 1), Instant::now());
            app.poll_reading(true);
            app.run_pending();

            assert!(
                !app.window_copy.is_armed(),
                "Facet's own Alt+PrtScn must disarm the Windows copy watch"
            );
            let got = copied.lock().unwrap();
            assert_eq!(got.len(), 1, "auto_save={auto_save}");
            let bmp = &got[0];
            assert_eq!(bmp.size, snip_geometry::Size { w: 240, h: 180 });
            // Pixel (0, 0) in cropped window corresponds to (100, 80): active window colour.
            assert_eq!(&bmp.bgra[0..4], &[0xE0, 0x80, 0x20, 0xFF]);
            // Pixel (60, 30) corresponds to (160, 110): overlapping window colour shows through.
            let overlap = (30 * 240 + 60) * 4;
            assert_eq!(&bmp.bgra[overlap..overlap + 4], &[0x10, 0x20, 0xF0, 0xFF]);
            drop(got);

            let want_toast = if auto_save {
                ToastSays::WindowCopiedAndSaved
            } else {
                ToastSays::WindowCopied
            };
            assert_eq!(
                app.waiting.toast,
                Some((
                    Rect {
                        left: 100,
                        top: 80,
                        right: 340,
                        bottom: 260,
                    },
                    want_toast,
                )),
                "auto_save={auto_save}"
            );
            assert!(app.waiting.card, "preview card/notification queued");

            if auto_save {
                // Dropping the sender joins this app's save worker, including its reply.
                app.saver = None;
                app.run_pending();
                assert!(!app.last.as_ref().is_some_and(|l| l.saving));
                let saved: Vec<_> = std::fs::read_dir(&save_dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .collect();
                assert_eq!(saved.len(), 1, "one PNG saved when auto_save is on");
                let bytes = std::fs::read(saved[0].path()).unwrap();
                let decoded = snip_output::encode::decode_png(&bytes).unwrap();
                assert_eq!(decoded.size, snip_geometry::Size { w: 240, h: 180 });
            } else {
                let saved: Vec<_> = std::fs::read_dir(&save_dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .collect();
                assert!(saved.is_empty(), "no file saved when auto_save is off");
            }

            drop(app);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // With copied_toast off, Alt+PrtScn still copies the window but clears the toast.
        let dir = app_test_path("alt-prtscn-no-toast");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = app_with_hidden_overlay(&dir);
        app.settings.screenshots.auto_save = false;
        app.settings.screenshots.sound = false;
        app.settings.screenshots.copied_toast = false;
        let copied = record_small_copies(&mut app);
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        let screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
        app.freeze = Box::new(move |device, _, _, _| {
            Frozen::from_pictures(device, &layout, std::slice::from_ref(&screen))
        });
        app.active_window_frame = |_| {
            Some(Rect {
                left: 20,
                top: 20,
                right: 120,
                bottom: 100,
            })
        };
        app.on_instant_capture(InstantRequest::new(Some(0x1111), 1), Instant::now());
        app.poll_reading(true);
        app.run_pending();
        assert_eq!(copied.lock().unwrap().len(), 1);
        assert_eq!(app.waiting.toast, None);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alt_prt_scn_fallbacks_never_fail_silently_and_respect_pause_and_busy() {
        let dir = app_test_path("alt-prtscn-fallbacks");
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = app_with_hidden_overlay(&dir);
        app.settings.screenshots.sound = false;
        let copied = record_small_copies(&mut app);

        // 1. Window gone since press (active_window_frame returns None): problem toast, no copy.
        app.active_window_frame = |_| None;
        app.on_instant_capture(InstantRequest::new(Some(0x9999), 1), Instant::now());
        assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
        assert!(copied.lock().unwrap().is_empty());
        app.toasts_said.clear();

        // 2. Freeze fails: problem toast, never silent.
        app.active_window_frame = |_| {
            Some(Rect {
                left: 50,
                top: 50,
                right: 300,
                bottom: 250,
            })
        };
        app.freeze = Box::new(|_, _, _, _| Err(CaptureError::Unsupported));
        app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
        assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
        assert!(copied.lock().unwrap().is_empty());
        app.toasts_said.clear();

        // 3. Window wholly off-screen after freeze: problem toast, no copy.
        let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
        let screen = Bitmap::new(snip_geometry::Size { w: 800, h: 600 });
        app.freeze = Box::new(move |device, _, _, _| {
            Frozen::from_pictures(device, &layout, std::slice::from_ref(&screen))
        });
        app.active_window_frame = |_| {
            Some(Rect {
                left: 2000,
                top: 2000,
                right: 2400,
                bottom: 2300,
            })
        };
        app.on_instant_capture(InstantRequest::new(Some(0x5678), 1), Instant::now());
        assert_eq!(app.toasts_said, [crate::window_copy::WINDOW_CAPTURE_FAILED]);
        assert!(copied.lock().unwrap().is_empty());
        app.toasts_said.clear();

        // 4. While paused: trigger ignored cleanly, no capture or toast.
        app.paused = true;
        app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
        assert!(app.toasts_said.is_empty());
        assert!(copied.lock().unwrap().is_empty());
        app.paused = false;

        // 5. A new press during Home's delay belongs to Windows.
        use snip_win::{Decision, KeyEvent, KeyMachine};

        let delay = Arc::clone(&app.delay_pending);
        app.request_screenshot(None, Some(250));
        let (bindings, _) = key_bindings(&app.settings.shortcuts, true, true, true);
        let mut keys = KeyMachine::new(bindings);
        let press = |vk| KeyEvent {
            vk,
            down: true,
            injected_by_us: false,
        };
        keys.on_event(press(0xA4)); // Left Alt
        assert_eq!(
            keys.on_event_with(press(0x2C), || !delay.load(Ordering::Acquire)),
            Decision::PassWindowCopy
        );
        // A trigger already queued before the delay must not start a second capture.
        app.on_instant_capture(InstantRequest::new(Some(0x1234), 1), Instant::now());
        assert!(app.toasts_said.is_empty());
        assert!(copied.lock().unwrap().is_empty());
        app.cancel_delay();
        assert!(!delay.load(Ordering::Acquire));

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_activation_change_syncs_app_key_routing() {
        let dir = app_test_path("activation-sync");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n",
        )
        .unwrap();
        let options = overlay_options();
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.ignore_system_closes = true;
        let overlay = app.overlay.as_mut().unwrap();
        overlay.hide_for_tests();
        let (bounds, layout) = single_monitor_layout();
        let mut grey = Bitmap::new(bounds.size());
        grey.bgra.fill(0x80);
        let device = overlay.device().unwrap();
        let frozen = Frozen::from_pictures(&device, &layout, &[grey]).unwrap();
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                Activation::Unfocused,
            )
            .unwrap();
        app.sync_key_routing();
        assert!(
            app.routing.keys,
            "unfocused overlay must enable hook key routing"
        );

        // Cursor-trap promotion notifies App via Event::OverlayActivationChanged -> turns
        // hook key routing off.
        app.overlay.as_mut().unwrap().promote_to_focused_for_tests();
        app.run_pending();
        assert_eq!(
            app.overlay.as_ref().unwrap().activation(),
            Some(Activation::Focused)
        );
        assert!(
            !app.routing.keys,
            "promoting to Focused must turn hook key routing off"
        );

        // Close cleanly.
        app.overlay
            .as_mut()
            .unwrap()
            .cancel(CloseReason::DisplayOff);
        app.run_pending();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_game_acquisition_routes_escape_only_until_ownership_or_cancel() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        const GAME: isize = 0x100;
        thread_local! {
            static FG: Cell<isize> = const { Cell::new(0) };
            static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        }
        fn queue(req: snip_win::ForegroundRequest) -> bool {
            REQS.with(|q| q.borrow_mut().push(req));
            true
        }

        let dir = app_test_path("pending-esc");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n",
        )
        .unwrap();
        let options = overlay_options();
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.ignore_system_closes = true;
        let probe = std::rc::Rc::new(FakeRouting::default());
        app.routing_probe = Some(std::rc::Rc::clone(&probe));
        let (bounds, layout) = single_monitor_layout();
        let make_frozen = |overlay: &mut Overlay| {
            let mut grey = Bitmap::new(bounds.size());
            grey.bgra.fill(0x80);
            let device = overlay.device().unwrap();
            Frozen::from_pictures(&device, &layout, &[grey]).unwrap()
        };

        // 1. Open Focused over a game with helper acquisition pending -> App routes Esc-only.
        FG.set(GAME);
        REQS.with(|q| q.borrow_mut().clear());
        {
            let overlay = app.overlay.as_mut().unwrap();
            overlay.hide_for_tests();
            overlay.set_foreground_hooks_for_tests(|| FG.get(), queue);
            overlay.set_full_screen_game(Some(Some(bounds)));
            let frozen = make_frozen(overlay);
            overlay
                .show_with(
                    frozen,
                    Vec::new(),
                    Mode::Rectangle,
                    false,
                    Activation::Focused,
                )
                .unwrap();
        }
        app.sync_key_routing();
        assert!(
            probe.escape.get(),
            "App::sync_key_routing must route Esc-only while game foreground acquisition is pending"
        );
        assert!(!probe.keys.get());

        // Esc arriving through App's event loop closes the overlay and clears Esc routing.
        app.handle_event(Event::OverlayKey(snip_win::OverlayKey {
            vk: VK_ESCAPE.0,
            ctrl: false,
            ctrl_used: false,
            shift: false,
            alt: false,
        }));
        app.run_pending();
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "Esc delivered through App while acquisition is pending must close the overlay"
        );
        assert!(
            !probe.escape.get(),
            "closing must clear Esc-only hook routing"
        );

        // 2. Ownership arrives via helper reply -> Event::OverlayActivationChanged clears Esc-only routing,
        //    and an Esc already queued right across that reply transition still closes the overlay.
        FG.set(GAME);
        REQS.with(|q| q.borrow_mut().clear());
        {
            let overlay = app.overlay.as_mut().unwrap();
            overlay.set_full_screen_game(Some(Some(bounds)));
            let frozen = make_frozen(overlay);
            overlay
                .show_with(
                    frozen,
                    Vec::new(),
                    Mode::Rectangle,
                    false,
                    Activation::Focused,
                )
                .unwrap();
        }
        let req = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
        app.sync_key_routing();
        assert!(probe.escape.get());
        FG.set(req.hwnd);
        app.overlay
            .as_mut()
            .unwrap()
            .finish_foreground_for_tests(req.wparam, true);
        app.run_pending();
        assert!(
            !probe.escape.get(),
            "confirmed ownership must clear Esc-only hook routing via Event::OverlayActivationChanged"
        );
        app.handle_event(Event::OverlayKey(snip_win::OverlayKey {
            vk: VK_ESCAPE.0,
            ctrl: false,
            ctrl_used: false,
            shift: false,
            alt: false,
        }));
        app.run_pending();
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "Esc already queued across the reply transition must still close the overlay"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_poll_mode_yields_during_fast_window_then_sleeps() {
        // While the copy thread copies, past the first 2 ms the loop sleeps until it wakes it.
        assert_eq!(read_poll_mode(Some(Duration::ZERO), true), ReadPoll::Yield);
        for elapsed in [
            None,
            Some(FAST_READ_POLL_WINDOW),
            Some(Duration::from_millis(10)),
        ] {
            assert_eq!(read_poll_mode(elapsed, true), ReadPoll::Wait(COPY_WAIT_MS));
        }
        assert_eq!(read_poll_mode(None, false), ReadPoll::Sleep(READ_POLL));
        assert_eq!(read_poll_mode(Some(Duration::ZERO), false), ReadPoll::Yield);
        assert_eq!(
            read_poll_mode(Some(Duration::from_micros(500)), false),
            ReadPoll::Yield
        );
        assert_eq!(
            read_poll_mode(Some(FAST_READ_POLL_WINDOW), false),
            ReadPoll::Sleep(READ_POLL)
        );
        assert_eq!(
            read_poll_mode(Some(Duration::from_millis(10)), false),
            ReadPoll::Sleep(READ_POLL)
        );
    }

    #[test]
    fn win_shift_r_over_locked_fullscreen_game_starts_quiet_instant_recording() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let dir = root
            .join("target")
            .join("tmp")
            .join(format!("snip-core-game-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        let videos = dir.join("videos");
        let videos_toml = videos.to_string_lossy().replace('\\', "\\\\");
        std::fs::write(
            &path,
            format!("[recording]\nenabled = true\ncountdown = true\nfolder = \"{videos_toml}\"\n"),
        )
        .unwrap();

        let core_pipe = format!(r"\\.\pipe\snip-core-game-rec-{}", std::process::id());
        let (req_tx, requests) = mpsc::channel();
        let req_tx = std::sync::Mutex::new(req_tx);
        let _server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&core_pipe),
            move |r| {
                // Core's question as it starts, not a job.
                if r == snip_ipc::VideoRequest::Report {
                    return snip_ipc::VideoReply::State {
                        state: snip_ipc::RecState::Idle,
                    };
                }
                let _ = req_tx.lock().unwrap().send(r);
                snip_ipc::VideoReply::Ok
            },
        )
        .unwrap();

        let freeze_called = Arc::new(AtomicBool::new(false));
        let freeze_flag = Arc::clone(&freeze_called);
        let exits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let exits_ref = Arc::clone(&exits);
        let options = Options {
            freeze: Box::new(move |_, _, _, _| {
                freeze_flag.store(true, Ordering::SeqCst);
                Err(CaptureError::Unsupported)
            }),
            video: Box::new(move |_| {
                let (tx, rx) = mpsc::channel();
                exits_ref.lock().unwrap().push(tx);
                Ok(crate::video_helper::VideoChild::simulated(rx))
            }),
            core_pipe,
            ..overlay_options()
        };
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.overlay.as_mut().unwrap().hide_for_tests();
        let game_monitor = Rect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        app.full_screen_check = || FullScreenCheck {
            state: snip_win::NotificationState::RunningD3dFullScreen,
            covers_monitor: true,
            pointer_hidden: true,
            pointer_clipped: true,
            non_game_app: false,
            foreground: Some(0x1234),
            monitor: Some(Rect {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1440,
            }),
        };

        // Principle 6: if live foreground moved to null (0) or another app before commit,
        // quiet instant recording MUST fail closed and never start.
        thread_local! {
            static LIVE_FG: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
        }
        app.overlay
            .as_mut()
            .unwrap()
            .set_foreground_hooks_for_tests(|| LIVE_FG.get(), |_| true);
        for bad_fg in [0isize, 0x5678] {
            LIVE_FG.set(bad_fg);
            app.on_trigger(Trigger::Record);
            assert!(
                !app.recording(),
                "quiet game recording must fail closed when live foreground is {bad_fg:#x}"
            );
            assert!(
                requests.try_recv().is_err(),
                "no Start request may reach the recorder when live foreground is {bad_fg:#x}"
            );
            assert!(
                !app.overlay.as_ref().unwrap().is_open(),
                "failed quiet game recording must not open the overlay"
            );
        }

        // First Win+Shift+R with confirmed game foreground: skips freeze + overlay, starts
        // quiet instant recording immediately.
        LIVE_FG.set(0x1234);
        app.on_trigger(Trigger::Record);
        assert!(
            !freeze_called.load(Ordering::SeqCst),
            "instant game recording must not freeze the screen"
        );
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "instant game recording must not open the overlay"
        );
        assert!(app.recording());
        let first = requests
            .recv_timeout(Duration::from_secs(5))
            .expect("Start request must reach the helper");
        match first {
            snip_ipc::VideoRequest::Start { job } => {
                assert!(job.quiet_game, "game recording must set quiet_game = true");
                assert!(
                    !job.countdown,
                    "instant game recording must override countdown to false"
                );
                assert!(!job.from_start_bar);
                assert_eq!(job.bar_reveal_delay_ms, 0);
                assert_eq!(
                    job.target,
                    snip_ipc::Target::Zone {
                        monitor: game_monitor.into(),
                        rect: game_monitor.into(),
                    }
                );
            }
            other => panic!("expected Start job, got {other:?}"),
        }

        // Second Win+Shift+R: toggles Stop cleanly.
        app.on_trigger(Trigger::Record);
        let second = requests
            .recv_timeout(Duration::from_secs(5))
            .expect("Stop request must reach the helper");
        assert_eq!(second, snip_ipc::VideoRequest::Stop);

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quiet_game_stop_copies_clip_suppresses_notification_and_keeps_copy_failure_warning() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct SpyNotifier {
            shown: Arc<Mutex<Vec<ClipNotice>>>,
        }
        impl Notifier for SpyNotifier {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, notice: Notice) {
                if let Some(clip) = notice.clip {
                    self.shown.lock().unwrap().push(clip);
                }
            }
            fn withdraw(&mut self, _capture: u64) {}
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let dir = root
            .join("target")
            .join("tmp")
            .join(format!("snip-core-quiet-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[screenshots]\nnotification = \"windows\"\n[recording]\nenabled = true\nauto_save = false\ngame_mode = true\ngame_hud = \"indicator\"\n",
        )
        .unwrap();

        let copied_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let copy_fail = Arc::new(AtomicBool::new(false));
        let shown: Arc<Mutex<Vec<ClipNotice>>> = Arc::new(Mutex::new(Vec::new()));

        let copied_ref = Arc::clone(&copied_paths);
        let fail_ref = Arc::clone(&copy_fail);
        let shown_ref = Arc::clone(&shown);
        let mut options = Options::headless(Box::new(Values::default()));
        options.system_changes = false;
        options.first_run_page = false;
        options.notifier = Box::new(move |_, _, _, _| {
            Some(Box::new(SpyNotifier {
                shown: Arc::clone(&shown_ref),
            }))
        });
        options.copy_file = Box::new(move |p, done| {
            copied_ref.lock().unwrap().push(p.to_path_buf());
            done(if fail_ref.load(Ordering::SeqCst) {
                Err(snip_output::ClipError::Win(WinError::new("copy failed", 1)))
            } else {
                Ok(())
            });
        });

        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.full_screen_check = || FullScreenCheck {
            state: snip_win::NotificationState::AcceptsNotifications,
            covers_monitor: false,
            pointer_hidden: false,
            pointer_clipped: false,
            non_game_app: false,
            foreground: None,
            monitor: None,
        };

        let clip = dir.join("data").join("temporary").join("clip-1.mp4");

        // 1. Quiet game stop with auto-save off and successful copy:
        //    clip goes on the clipboard, interactive notification & duplicate toast are suppressed.
        app.show_endings(vec![
            Ending::Copy {
                path: clip.clone(),
                temporary: true,
            },
            Ending::Saved {
                path: clip.clone(),
                thumbnail: None,
                warning: None,
                quiet_game: true,
            },
        ]);
        app.run_pending();
        assert_eq!(*copied_paths.lock().unwrap(), vec![clip.clone()]);
        assert!(
            shown.lock().unwrap().is_empty(),
            "quiet_game success must suppress Windows notification"
        );
        assert!(
            app.clip_card().is_none(),
            "quiet_game success must suppress Corner Preview Card"
        );
        assert!(
            app.toasts_said.is_empty(),
            "quiet_game with GameHud enabled must not emit a duplicate Copied toast"
        );

        // 2. Quiet game stop when clipboard copy FAILS: warning must still be shown.
        copy_fail.store(true, Ordering::SeqCst);
        app.show_endings(vec![
            Ending::Copy {
                path: clip.clone(),
                temporary: true,
            },
            Ending::Saved {
                path: clip.clone(),
                thumbnail: None,
                warning: None,
                quiet_game: true,
            },
        ]);
        app.run_pending();
        let notices = shown.lock().unwrap().clone();
        assert_eq!(notices.len(), 1, "copy failure warning must not be hidden");
        match &notices[0] {
            ClipNotice::Saved { warning, .. } => {
                assert_eq!(
                    *warning,
                    Some(snip_render::ClipWarning::new(
                        crate::record_flow::COPY_FAILED_TITLE,
                        crate::record_flow::COPY_FAILED,
                    ))
                );
            }
            other => panic!("expected ClipNotice::Saved with COPY_FAILED, got {other:?}"),
        }

        // 3. TooShort during quiet game: suppressed when GameHud is on, shown when GameHud is off.
        app.toasts_said.clear();
        app.show_endings(vec![Ending::Toast {
            problem: false,
            text: crate::record_flow::TOO_SHORT,
            quiet_game: true,
        }]);
        assert!(
            app.toasts_said.is_empty(),
            "GameHud already shows TooShort when enabled"
        );
        app.settings.recording.game_hud = snip_settings::GameHudMode::Off;
        app.show_endings(vec![Ending::Toast {
            problem: false,
            text: crate::record_flow::TOO_SHORT,
            quiet_game: true,
        }]);
        assert_eq!(app.toasts_said, [crate::record_flow::TOO_SHORT]);

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pin made from a capture says "Pinned to screen" on the top toast, once; with the
    /// "copied" toast turned off, nothing. Headless: the toast is only asked for.
    #[test]
    fn a_new_pin_says_pinned_to_screen_unless_the_copied_toast_is_off() {
        let dir = app_test_path("pinned-toast");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), "").unwrap();
        let mut app = headless_app(&dir);
        assert!(app.settings.screenshots.copied_toast, "on by default");
        let area = Rect {
            left: 100,
            top: 120,
            right: 500,
            bottom: 420,
        };
        app.say_pinned(area);
        assert_eq!(app.toasts_said, [snip_render::TOAST_TEXT_PINNED]);
        app.toasts_said.clear();
        app.settings.screenshots.copied_toast = false;
        app.say_pinned(area);
        assert!(app.toasts_said.is_empty());
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_pin_picture_answers_the_pending_save_and_later_requests() {
        let dir = scratch_dir("pin-no-png");
        let mut app = headless_app(&dir);
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        app.pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        let id = app
            .pins
            .pin_bitmap(&renderer, &filled(100, 100, [255; 4]), Point { x: 0, y: 0 })
            .unwrap();
        app.pin_request(id, PinRequest::SaveAs);
        assert!(app.toasts_said.is_empty());
        app.pin_png_failed(id);
        app.pin_png_failed(id);
        assert_eq!(app.toasts_said, [crate::editor_window::SAVE_FAILED]);
        app.toasts_said.clear();
        app.pin_request(id, PinRequest::SaveAs);
        app.pin_request(id, PinRequest::Edit);
        assert_eq!(
            app.toasts_said,
            [
                crate::editor_window::SAVE_FAILED,
                crate::open_picture::OPEN_BUSY
            ]
        );
        assert!(app.pins.png(id).is_none());
        assert_eq!(app.pins.count(), 1);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A pin's Copy says "Copied to clipboard" on the top toast, unless the "copied" toast is
    /// off; a failed copy always says so. Headless: the toast is only asked for.
    #[test]
    fn a_pin_copy_says_copied_unless_the_copied_toast_is_off() {
        let dir = app_test_path("pin-copied");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), "").unwrap();
        let mut app = headless_app(&dir);
        let area = Rect {
            left: 100,
            top: 120,
            right: 500,
            bottom: 420,
        };
        app.say_pin_copied(CopyEnd::Copied, area);
        assert_eq!(app.toasts_said, [crate::record_flow::COPIED]);
        app.toasts_said.clear();
        app.settings.screenshots.copied_toast = false;
        app.say_pin_copied(CopyEnd::Copied, area);
        assert!(app.toasts_said.is_empty());
        app.say_pin_copied(CopyEnd::Failed, area);
        assert_eq!(app.toasts_said, [crate::record_flow::COPY_FAILED_TITLE]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pin menu's rows and a focused pin's keys map to their actions.
    #[test]
    fn pin_menu_rows_and_keys_map_to_actions() {
        assert_eq!(
            pin_menu_action(TrayItem::PinCopy, Some(100)),
            Some(PinAction::Copy)
        );
        assert_eq!(
            pin_menu_action(TrayItem::PinOpacity, Some(60)),
            Some(PinAction::Opacity(60))
        );
        assert_eq!(
            pin_menu_action(TrayItem::PinCloseAll, None),
            Some(PinAction::CloseAll)
        );
        assert_eq!(
            pin_menu_action(TrayItem::PinZoom100, None),
            Some(PinAction::Zoom100)
        );
        assert_eq!(
            pin_menu_action(TrayItem::PinClickThrough, None),
            Some(PinAction::ClickThrough)
        );
        assert_eq!(
            pin_menu_action(TrayItem::RestorePin, None),
            Some(PinAction::Restore)
        );
        assert_eq!(
            pin_menu_action(TrayItem::PinHideAll, None),
            Some(PinAction::HideAll)
        );
        assert_eq!(pin_menu_action(TrayItem::Settings, None), None);
        assert_eq!(pin_key(u16::from(b'C'), true, false), Some(PinAction::Copy));
        assert_eq!(
            pin_key(u16::from(b'S'), true, false),
            Some(PinAction::SaveAs)
        );
        assert_eq!(
            pin_key(u16::from(b'0'), true, false),
            Some(PinAction::Zoom100)
        );
        assert_eq!(pin_key(0xBB, true, false), Some(PinAction::ZoomBy(1)));
        assert_eq!(
            pin_key(u16::from(b'T'), true, true),
            Some(PinAction::Restore)
        );
        assert_eq!(pin_key(u16::from(b'T'), true, false), None);
        assert_eq!(pin_key(u16::from(b'C'), false, false), None);
    }

    /// A fresh data folder for one test. It never has a `..` part: the recording job's
    /// path checks refuse those, as they must for a real data folder.
    fn scratch_dir(tag: &str) -> PathBuf {
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .ancestors()
                    .nth(2)
                    .expect("the crate sits two folders below the workspace")
                    .join("target")
            });
        let dir = base.join("tmp").join(format!(
            "snip-core-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn refused_choices_are_told_once_until_the_file_text_changes() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch_dir("watch-refused");
        let path = dir.join("settings.toml");
        let original = "[general]\nfirst_run_done = true\n";
        std::fs::write(&path, original).unwrap();
        let mut app = headless_app(&dir);
        drop(app.watcher.take());
        let (mut seen, _) = Seen::at_start(&path);
        let stop = AtomicBool::new(false);
        let reloader = app.settings_reloader();
        for round in 1..=2 {
            // Share reads and writes but refuse the writer's rename.
            let held = std::fs::File::options()
                .read(true)
                .share_mode(3)
                .open(&path)
                .unwrap();
            for _ in 0..4 {
                let choice = !app.settings.screenshots.picker_copy_on_click;
                app.remember_copy_on_click(choice);
                app.settings_writer.flush();
                app.run_pending();
                if let Some(look) = reloader.load(Some((&stop, &mut seen))) {
                    app.apply_reloaded_settings(look);
                }
                assert_eq!(app.settings.screenshots.picker_copy_on_click, choice);
            }
            drop(held);
            assert_eq!(app.toasts_said, vec![SETTINGS_NOT_SAVED; round]);
            if round == 1 {
                std::fs::write(&path, format!("{original}# edited\n")).unwrap();
                app.apply_reloaded_settings(reloader.load(Some((&stop, &mut seen))).unwrap());
            }
        }
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_settings_refusal_held_while_locked_survives_another_toast() {
        let dir = scratch_dir("watch-refused-locked");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general]\nfirst_run_done = true\n").unwrap();
        let mut app = headless_app(&dir);
        drop(app.watcher.take());
        let (send, toasts) = std::sync::mpsc::channel();
        app.test_toast = Some(send);
        app.set_locked(true);
        app.tell_not_saved();
        app.show_toast(Rect::default(), ToastSays::Copied);
        app.tell_not_saved();
        assert!(toasts.try_recv().is_err());
        app.set_locked(false);
        app.run_pending();
        app.show_waiting();
        assert_eq!(toasts.try_recv().unwrap(), ToastSays::Copied);
        assert_eq!(toasts.try_recv().unwrap().text(), SETTINGS_NOT_SAVED);
        assert!(toasts.try_recv().is_err());
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_return_to_the_same_file_after_a_local_choice_counts() {
        let dir = scratch_dir("watch-local");
        let path = dir.join("settings.toml");
        let original =
            "[general]\nfirst_run_done = true\n[screenshots]\npicker_copy_on_click = false\n";
        std::fs::write(&path, original).unwrap();
        let mut app = headless_app(&dir);
        // Drive the settled callback ourselves, independently of notification timing.
        drop(app.watcher.take());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let (mut seen, _) = Seen::at_start(&path);
        let stop = AtomicBool::new(false);
        let reloader = app.settings_reloader();
        let mut changed = || reloader.load(Some((&stop, &mut seen)));
        assert!(changed().is_none());

        assert!(!app.settings.screenshots.picker_copy_on_click);
        app.remember_copy_on_click(true);
        app.settings_writer.flush();
        assert!(app.settings.screenshots.picker_copy_on_click);
        let written = std::fs::read_to_string(&path).unwrap();
        let read = snip_settings::read(&written).unwrap();
        assert!(read.settings.screenshots.picker_copy_on_click);
        std::fs::write(&path, original).unwrap();
        if let Some(look) = changed() {
            app.apply_reloaded_settings(look);
        }
        let kept_local = app.settings.screenshots.picker_copy_on_click;
        assert!(changed().is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
        assert!(
            !kept_local,
            "Core ignored the user's return to the original file"
        );
    }

    #[test]
    fn a_return_to_the_notified_file_after_the_flush_counts() {
        let dir = scratch_dir("watch-flush");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "").unwrap();
        let (mut seen, _) = Seen::at_start(&path);
        let writer = snip_settings::Writer::start(path.clone(), || ());
        let reloader = SettingsReloader {
            path: path.clone(),
            flusher: writer.flusher(),
            write_gen: Arc::default(),
            looks: Arc::new(AtomicU64::new(1)),
        };
        let stop = AtomicBool::new(false);
        let paused = |look: Option<SettingsLook>| {
            let SettingsFound::Good(read, _) = look.expect("a new reading").found else {
                panic!("expected valid settings");
            };
            read.settings.general.paused
        };
        let a = "[general]\npaused = false\n";
        std::fs::write(&path, a).unwrap();
        // The folder changed with A on disk. A queued write makes B before the read.
        writer.write(
            snip_settings::Edit::Set {
                section: "general",
                key: "paused",
                value: "true".into(),
            },
            |s| s.general.paused,
        );
        let mut changed = || reloader.load(Some((&stop, &mut seen)));
        assert!(paused(changed()));
        std::fs::write(&path, a).unwrap();
        assert!(!paused(changed()), "the watcher must remember B");
        assert!(changed().is_none(), "a neighbouring file stays quiet");

        // The pipe can also read B between notifications, without going through Seen.
        std::fs::write(&path, "[general]\npaused = true\n").unwrap();
        assert!(paused(reloader.load(None)));
        std::fs::write(&path, a).unwrap();
        assert!(!paused(changed()));
        assert!(changed().is_none());
        drop(writer);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `SettingsReloader::load` flushes pending Core writes and parses the resulting file off
    /// the UI thread, and aborts immediately when the watcher's stop flag is set.
    #[test]
    fn settings_reloader_flushes_and_honours_stop_flag() {
        let dir = scratch_dir("reloader");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "").unwrap();
        let writer = snip_settings::Writer::start(path.clone(), || ());
        let write_gen = Arc::new(AtomicU64::new(0));
        let reloader = SettingsReloader {
            path: path.clone(),
            flusher: writer.flusher(),
            write_gen: Arc::clone(&write_gen),
            looks: Arc::default(),
        };

        let stopped = AtomicBool::new(true);
        let (mut seen, _) = Seen::at_start(&path);
        assert!(
            reloader.load(Some((&stopped, &mut seen))).is_none(),
            "stop flag must abort before flushing or reading"
        );

        writer.write(
            snip_settings::Edit::Set {
                section: "screenshots",
                key: "copied_toast",
                value: "false".to_owned(),
            },
            |s| !s.screenshots.copied_toast,
        );
        write_gen.fetch_add(1, Ordering::AcqRel);

        let bg_reloader = reloader.clone();
        let look = std::thread::spawn(move || bg_reloader.load(None))
            .join()
            .unwrap()
            .expect("only a stop ends a look without an answer");
        assert_eq!(look.write_gen, 1);
        let SettingsFound::Good(loaded, _) = look.found else {
            panic!("reloader must flush the queued write and read settings");
        };
        assert!(!loaded.settings.screenshots.copied_toast);

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The newest look at the settings file, begun after `write_gen` writes of Core's.
    fn newest_look(app: &App, write_gen: u64, settings: Settings) -> SettingsLook {
        SettingsLook {
            write_gen,
            order: app.settings_looks.fetch_add(1, Ordering::AcqRel),
            found: SettingsFound::Good(Box::new(settings.into()), Arc::default()),
        }
    }

    /// A stale off-thread settings snapshot (from an earlier write generation) must never
    /// overwrite a newer in-memory Core write, while a matching generation applies cleanly.
    #[test]
    fn apply_reloaded_settings_rejects_stale_write_generation() {
        let dir = scratch_dir("stale-gen");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[screenshots]\ncopied_toast = true\n").unwrap();
        let options = Options::headless(Box::new(Values::default()));
        let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
        assert!(app.settings.screenshots.copied_toast);

        // Simulate Core updating a setting in memory and queueing the write (write_gen -> 1).
        app.settings.screenshots.copied_toast = false;
        app.write_setting("screenshots", "copied_toast", "false", |s| {
            !s.screenshots.copied_toast
        });
        assert_eq!(app.settings_write_gen.load(Ordering::Acquire), 1);

        // A stale off-thread snapshot taken at write_gen 0 still says copied_toast = true.
        let mut stale = Settings::default();
        stale.screenshots.copied_toast = true;
        app.apply_reloaded_settings(newest_look(&app, 0, stale));
        assert!(
            !app.settings.screenshots.copied_toast,
            "stale snapshot must not revert Core's newer in-memory setting"
        );
        assert!(app.settings_reload_pending);

        // Once a snapshot matching write_gen 1 arrives, it applies cleanly.
        let mut fresh = Settings::default();
        fresh.screenshots.copied_toast = false;
        fresh.screenshots.auto_copy_edits = !app.settings.screenshots.auto_copy_edits;
        let expected_auto_copy = fresh.screenshots.auto_copy_edits;
        app.apply_reloaded_settings(newest_look(&app, 1, fresh));
        assert_eq!(app.settings.screenshots.auto_copy_edits, expected_auto_copy);

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pipe's `SettingsChanged` answers `Ok` only for settings applied: a read that a
    /// write of Core's overtook is refused untouched (the pipe reads again), never applied
    /// later behind its back.
    #[test]
    fn apply_current_settings_refuses_a_stale_read_and_applies_a_current_one() {
        let dir = scratch_dir("current-gen");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[screenshots]\ncopied_toast = true\n").unwrap();
        let options = Options::headless(Box::new(Values::default()));
        let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
        app.settings.screenshots.copied_toast = false;
        app.write_setting("screenshots", "copied_toast", "false", |s| {
            !s.screenshots.copied_toast
        });

        let mut stale = Settings::default();
        stale.screenshots.copied_toast = true;
        assert!(!app.apply_current_settings(newest_look(&app, 0, stale)));
        assert!(!app.settings.screenshots.copied_toast);
        assert!(!app.settings_reload_pending, "the pipe reads again itself");

        let mut fresh = Settings::default();
        fresh.screenshots.auto_copy_edits = !app.settings.screenshots.auto_copy_edits;
        let expected = fresh.screenshots.auto_copy_edits;
        assert!(app.apply_current_settings(newest_look(&app, 1, fresh)));
        assert_eq!(app.settings.screenshots.auto_copy_edits, expected);

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pass 5 Finding 1: Alt+Tab from a full-screen game to another application during the
    /// freeze must cancel cleanly before showing in both Focused (clipped) and Unfocused
    /// (unclipped) modes, never storing the foreign window as `shown_over`, never requesting
    /// foreground against it, and never routing hook keys over it.
    #[test]
    fn alt_tab_during_freeze_cancels_before_show_in_both_modes() {
        use snip_win::NotificationState::Busy;

        const GAME_HWND: isize = 0x7100;
        const FOREIGN_HWND: isize = 0x7200;
        thread_local! {
            static FG: Cell<isize> = const { Cell::new(0) };
            static POINTER_CLIPPED: Cell<bool> = const { Cell::new(false) };
            static HELPER_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        }
        fn queue_fg(req: snip_win::ForegroundRequest) -> bool {
            HELPER_REQS.with(|q| q.borrow_mut().push(req));
            true
        }

        let (bounds, layout) = single_monitor_layout();
        let dir = scratch_dir("alt-tab-freeze");
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n[screenshots]\nmode = \"rectangle\"\nrectangle_zones = \"off\"\n[recording]\ngame_mode = false\n",
        )
        .unwrap();

        let fake_layout = layout.clone();
        let options = Options {
            freeze: Box::new(move |device, _live_layout, _warm, _defer_clean| {
                // Simulate Alt+Tab to a foreign app during the screen freeze.
                FG.set(FOREIGN_HWND);
                let mut grey = Bitmap::new(bounds.size());
                grey.bgra.fill(0x80);
                Frozen::from_pictures(device, &fake_layout, &[grey])
            }),
            full_screen_check: || FullScreenCheck {
                state: Busy,
                covers_monitor: true,
                pointer_hidden: false,
                pointer_clipped: POINTER_CLIPPED.get(),
                non_game_app: false,
                foreground: Some(GAME_HWND as u64),
                monitor: Some(Rect {
                    left: 0,
                    top: 0,
                    right: 640,
                    bottom: 360,
                }),
            },
            ..overlay_options()
        };
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        app.ignore_system_closes = true;
        let probe = std::rc::Rc::new(FakeRouting::default());
        app.routing_probe = Some(std::rc::Rc::clone(&probe));
        {
            let overlay = app.overlay.as_mut().unwrap();
            overlay.hide_for_tests();
            overlay.set_foreground_hooks_for_tests(|| FG.get(), queue_fg);
        }

        // Case 1: Focused opening mode (clipped pointer over game), Alt+Tab during freeze.
        FG.set(GAME_HWND);
        POINTER_CLIPPED.set(true);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
        app.capture(Start::Overlay(Some(ModeName::Rectangle)));
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "Alt+Tab during freeze must cancel before showing a Focused game overlay"
        );
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "must never queue foreground acquisition against the foreign window"
        );
        assert!(
            !probe.keys.get() && !probe.escape.get(),
            "must not route keys over the foreign window"
        );

        // Case 2: Unfocused opening mode (unclipped pointer over game), Alt+Tab during freeze.
        FG.set(GAME_HWND);
        POINTER_CLIPPED.set(false);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
        app.capture(Start::Overlay(Some(ModeName::Rectangle)));
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "Alt+Tab during freeze must cancel before showing an Unfocused game overlay"
        );
        assert!(
            HELPER_REQS.with(|q| q.borrow().is_empty()),
            "must never queue foreground acquisition against the foreign window"
        );
        assert!(
            !probe.keys.get() && !probe.escape.get(),
            "must not route hook keys over the foreign window"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Automatic saves in one second take `(2)`, `(3)` and so on; none is numbered twice.
    #[test]
    fn concurrent_auto_saves_in_same_second_do_not_double_number() {
        let dir = app_test_path("same-second-race");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let when = LocalTime {
            year: 2026,
            month: 10,
            day: 25,
            hour: 2,
            minute: 30,
            second: 0,
        };
        let base_name = file_name(Kind::Screenshot, when, "png");
        // Pre-occupy the unnumbered file so every concurrent save races for `(2)`.
        std::fs::write(dir.join(&base_name), b"first").unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for i in 0..4u8 {
            let dir = dir.clone();
            let base_name = base_name.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let job = SaveJob {
                    capture: u64::from(i) + 1,
                    picture: SavePicture::Encode(
                        Arc::new(filled(4, 4, [i, 10, 20, 255])),
                        ImageFormat::Png,
                    ),
                    target: SaveTarget::Auto {
                        folder: dir,
                        name: base_name,
                    },
                    pin: Some(PinId(u64::from(i) + 1)),
                };
                save(job.picture, &job.target, job.pin, |_, _, _| {
                    barrier.wait();
                })
            }));
        }

        let mut names: Vec<String> = handles
            .into_iter()
            .map(|h| match h.join().unwrap() {
                SaveOutcome::Saved(p) => p.file_name().unwrap().to_string_lossy().into_owned(),
                other => panic!("not saved: {other:?}"),
            })
            .collect();
        names.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            names,
            vec![
                "Screenshot 2026-10-25 023000 (2).png",
                "Screenshot 2026-10-25 023000 (3).png",
                "Screenshot 2026-10-25 023000 (4).png",
                "Screenshot 2026-10-25 023000 (5).png",
            ]
        );
    }
}
