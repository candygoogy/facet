//! What a start is given: folders, switches and the stand-ins tests use.

use super::*;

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
pub(super) enum CaptureImage {
    Bitmap(Arc<Bitmap>),
    Dib(snip_output::DibBlock, snip_output::PictureReceiver),
}

pub(super) struct CopyReply {
    pub(super) capture: u64,
    pub(super) mailbox: Mailbox,
}

impl CopyReply {
    pub(super) fn send(
        self,
        result: Result<(), snip_output::ClipError>,
        steps: snip_output::PlaceSteps,
    ) {
        self.mailbox.send(Event::Copied {
            capture: self.capture,
            result,
            steps,
            at: Instant::now(),
        });
    }
}

pub(super) type CopyImageFn =
    Box<dyn Fn(CaptureImage, snip_output::ClipTicket, CopyReply) -> snip_output::ClipPng>;

pub(super) fn copy_capture(
    image: CaptureImage,
    ticket: snip_output::ClipTicket,
    reply: CopyReply,
) -> snip_output::ClipPng {
    let dib = match image {
        CaptureImage::Bitmap(bitmap) => snip_output::Dib::Of(bitmap),
        CaptureImage::Dib(block, later) => snip_output::Dib::Made(block, later),
    };
    snip_output::copy_timed(dib, ticket, move |result, steps| reply.send(result, steps))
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
