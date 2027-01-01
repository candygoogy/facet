//! snip-ui's two links to the rest of snip: Core over its named pipe ([`CoreClient`]) and
//! the settings file ([`SettingsStore`]).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_ipc::{AudioChanges, AudioChoice, IpcError, Reply, Request};
use snip_settings::{Edit, Online, Settings, WriteError, edits_between, write_values};
use tracing::{info, warn};

/// When set, the settings file lives in this folder instead of `%APPDATA%\Facet`, and the
/// pipe and the single instance are that folder's own: Core's `SNIP_DATA_DIR`
/// (`snip_core::DATA_DIR_VAR`), read the same way, so a test copy of snip-ui talks to the
/// test copy of Core and writes the test's settings file only. Read only with the
/// `test-hooks` feature.
pub const DATA_DIR_VAR: &str = "SNIP_DATA_DIR";

/// How long one request to Core may take, the wait for a free pipe instance included.
const REQUEST_TIMEOUT_MS: u32 = 2000;
/// How long [`CoreClient::start_core_if_needed`] waits for a Core it started to answer.
const CORE_START_WAIT: Duration = Duration::from_secs(5);
/// Ask more often around the usual ~100 ms start, then back off for a slow start.
fn core_start_poll(elapsed: Duration) -> Duration {
    let quick = Duration::from_millis(200);
    if elapsed < quick {
        // The extra pipe opens and sleeps must not push the 200 ms check back.
        Duration::from_millis(20).min(quick - elapsed)
    } else {
        Duration::from_millis(100)
    }
}
/// Core's file name, beside facet-ui.exe.
const CORE_EXE: &str = "facet.exe";

/// The folder `SNIP_DATA_DIR` names, if it is set and not empty.
pub fn data_dir_override() -> Option<PathBuf> {
    snip_win::test_var_os!(DATA_DIR_VAR)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// The settings file, as Core finds it: `<SNIP_DATA_DIR>\settings.toml`, else
/// `%APPDATA%\Facet\settings.toml` (after moving the copy named snip's folder there, see
/// [`settled`]). `None` when neither variable is set.
pub fn settings_path() -> Option<PathBuf> {
    if let Some(dir) = data_dir_override() {
        return Some(dir.join("settings.toml"));
    }
    let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
    let file = snip_settings::settings_file(&appdata);
    let dir = settled(
        &snip_settings::legacy_settings_dir(&appdata),
        file.parent()?,
    );
    Some(dir.join(file.file_name()?))
}

/// Facet's data folder, as Core finds it: `SNIP_DATA_DIR`, else `%LOCALAPPDATA%\Facet`
/// (after moving the copy named snip's folder there, see [`settled`]). Core keeps its logs
/// in its `logs` folder. `None` when neither variable is set.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = data_dir_override() {
        return Some(dir);
    }
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(settled(
        &snip_settings::legacy_data_dir(&local),
        &snip_settings::data_dir(&local),
    ))
}

/// The folder to use of the copy named snip's `old` one and Facet's `new` one, as Core
/// chooses. With `old` gone (every start after the first) that is
/// one metadata call. While Core runs, the folder it uses, untouched: only the copy holding
/// Core's instance moves folders, so an old snip Core never has its folder moved under it.
/// Otherwise this window moves it ([`snip_win::legacy::migrate_folder`]) before it reads
/// or writes the settings, so a window opened before Core's first start reads the user's
/// settings, never the defaults.
fn settled(old: &Path, new: &Path) -> PathBuf {
    use snip_win::legacy::{self, FolderMove};
    if !old.is_dir() {
        return new.to_path_buf();
    }
    if !snip_win::wait_for_instance_free(legacy::CORE_INSTANCE, Duration::ZERO) {
        return legacy::current(old, new).to_path_buf();
    }
    let outcome = legacy::migrate_folder(old, new);
    match &outcome {
        FolderMove::Nothing => {}
        FolderMove::Moved => info!("moved to Facet's folder"),
        FolderMove::UseOld(_) => {
            warn!("cannot move it to Facet's folder");
        }
        FolderMove::Conflict => {
            warn!("both this folder and Facet's exist: nothing merged, Facet's is used")
        }
    }
    outcome.folder(old, new).to_path_buf()
}

/// The name of snip-ui's single instance: one per data folder, as Core's.
pub fn instance_name() -> String {
    snip_ipc::ui_instance(data_dir_override().as_deref())
}

/// Something that passes a request on to Core without waiting for its answer.
pub trait Tell {
    /// Sends `request`; failures are logged, not returned.
    fn tell(&self, request: Request);
}

/// Only an audio-aware Core can report that it has deferred a change.
/// A legacy status also lacks audio, but polling it will never supply the values.
pub struct SettingsStatus {
    /// Core's status reply.
    pub reply: Reply,
    /// Recheck after the open overlay has applied its pending settings.
    pub deferred: bool,
}

impl SettingsStatus {
    fn live(reply: Reply) -> Self {
        Self {
            deferred: matches!(reply, Reply::Status { audio: None, .. }),
            reply,
        }
    }

    fn ordinary(reply: Reply) -> Self {
        Self {
            reply,
            deferred: false,
        }
    }
}

/// What a window asks of Core and waits for. Each call blocks: off the UI thread.
pub trait CoreLink: Send + Sync {
    /// Sends `request` and waits for Core's answer.
    fn send(&self, request: Request) -> Result<Reply, IpcError>;

    /// Sends `request` with a custom `timeout_ms` (for slow operations such as decoding a
    /// large picture file). Defaults to [`CoreLink::send`].
    fn send_with_timeout(&self, request: Request, _timeout_ms: u32) -> Result<Reply, IpcError> {
        self.send(request)
    }

    /// True when Core answers, after starting it if it did not.
    fn start_if_needed(&self) -> bool;

    /// Settings asks for the values in use as well as the ordinary status.
    fn settings_status(&self, changed: bool) -> Option<SettingsStatus> {
        if changed {
            let _ = self.send(Request::SettingsChanged);
        }
        self.status().map(SettingsStatus::ordinary)
    }

    /// Core's state, or `None` when no Core answers (or it answers with something else).
    fn status(&self) -> Option<Reply> {
        match self.send(Request::Status) {
            Ok(reply @ Reply::Status { .. }) => Some(reply),
            _ => None,
        }
    }
}

/// Core, over the named pipe of this session's Core ([`snip_ipc::session_pipe_name`], for
/// the data folder of `SNIP_DATA_DIR` if set).
#[derive(Debug, Clone)]
pub struct CoreClient {
    /// `None` when this process's session or user could not be read: every request then
    /// fails as if no Core ran.
    pipe: Option<String>,
}

impl Default for CoreClient {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreClient {
    /// The client of this session's Core.
    pub fn new() -> CoreClient {
        let dir = data_dir_override();
        let pipe = match snip_ipc::session_pipe_name(dir.as_deref()) {
            Ok(name) => Some(name),
            Err(e) => {
                warn!("pipe: cannot find this session's user: {e:?}");
                None
            }
        };
        CoreClient { pipe }
    }

    /// The client of the server on the pipe `name`: a test's own Core, never the user's.
    pub fn on_pipe(name: String) -> CoreClient {
        CoreClient { pipe: Some(name) }
    }

    /// Core's state, or `None` when no Core answers (or it answers with something else).
    pub fn status(&self) -> Option<Reply> {
        CoreLink::status(self)
    }

    /// Sends `r` to Core and waits for its answer, at most 2 s. Blocks: not for a frame.
    ///
    /// Core gets this program's right to bring a window to the front first, as `facet.exe`
    /// gives it: the overlay of a capture asked for here must take the focus, after the
    /// window that asked has closed.
    pub fn send(&self, r: Request) -> Result<Reply, IpcError> {
        self.send_with_timeout(r, REQUEST_TIMEOUT_MS)
    }

    /// Sends `r` to Core and waits up to `timeout_ms` for its answer.
    pub fn send_with_timeout(&self, r: Request, timeout_ms: u32) -> Result<Reply, IpcError> {
        let Some(pipe) = &self.pipe else {
            return Err(IpcError::NoServer);
        };
        snip_ipc::send_with(pipe, &r, timeout_ms, allow_front)
    }

    /// True when Core answers, after starting it if it did not: `facet.exe` from snip-ui's
    /// own folder, never from a path found elsewhere, then up to 5 s for it to answer.
    /// Blocks meanwhile: call it off the UI thread.
    pub fn start_core_if_needed(&self) -> bool {
        if self.status().is_some() {
            return true;
        }
        let Some(exe) = core_path() else {
            warn!("core: cannot find facet-ui's folder");
            return false;
        };
        if let Err(e) = snip_win::relaunch(&exe, &[]) {
            warn!("core: cannot start: {e}");
            return false;
        }
        info!("core: started");
        let started = Instant::now();
        while started.elapsed() < CORE_START_WAIT {
            if self.status().is_some() {
                return true;
            }
            std::thread::sleep(core_start_poll(started.elapsed()));
        }
        warn!("core: started but did not answer");
        false
    }
}

impl CoreLink for CoreClient {
    fn settings_status(&self, changed: bool) -> Option<SettingsStatus> {
        match self.send(Request::SettingsStatus(AudioChanges::default())) {
            Ok(reply @ Reply::Status { .. }) => Some(SettingsStatus::live(reply)),
            // An older Core rejects unknown messages. Ordinary status still works,
            // but the audio defaults are unknown.
            _ => {
                if changed {
                    let _ = self.send(Request::SettingsChanged);
                }
                self.status().map(SettingsStatus::ordinary)
            }
        }
    }

    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        CoreClient::send(self, request)
    }

    fn send_with_timeout(&self, request: Request, timeout_ms: u32) -> Result<Reply, IpcError> {
        CoreClient::send_with_timeout(self, request, timeout_ms)
    }

    fn start_if_needed(&self) -> bool {
        self.start_core_if_needed()
    }
}

impl Tell for CoreClient {
    /// Sends on a thread of its own, so a busy Core never holds up a frame.
    fn tell(&self, request: Request) {
        let client = self.clone();
        let spawned = std::thread::Builder::new()
            .name("snip-ui-tell".into())
            .spawn(move || match client.send(request) {
                // Core watches the settings file too; one that does not run reads it at start.
                Ok(_) | Err(IpcError::NoServer) => {}
                Err(e) => warn!("pipe: request not answered: {e:?}"),
            });
        if spawned.is_err() {
            warn!("pipe: cannot start the thread that sends a request");
        }
    }
}

/// Lets the process `pid` bring a window to the front.
fn allow_front(pid: u32) {
    snip_win::allow_foreground(pid);
}

/// `facet.exe` in facet-ui.exe's folder.
fn core_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(CORE_EXE))
}

/// Shown at once and saved off the UI thread. Core handles audio clicks.
#[derive(Clone)]
pub enum Change {
    /// An ordinary setting.
    Other(Arc<dyn Fn(&mut Settings) + Send + Sync>),
    /// The user's answer to online access.
    Online(bool),
    /// Record the microphone.
    Microphone(AudioChoice),
    /// Record the PC's sound.
    SystemSound(AudioChoice),
}

impl Change {
    /// The user pressed Try again: a switch click counts from now.
    pub(crate) fn asked_again(&mut self) {
        if let Self::Microphone(choice) | Self::SystemSound(choice) = self {
            *choice = AudioChoice::now(choice.value);
        }
    }

    pub(crate) fn apply(&self, s: &mut Settings) {
        match self {
            Self::Other(f) => f(s),
            Self::Online(yes) => s.general.online = if *yes { Online::On } else { Online::Off },
            Self::Microphone(choice) => s.recording.microphone = choice.value,
            Self::SystemSound(choice) => s.recording.system_sound = choice.value,
        }
    }
}

/// What Try again writes of a failed `batch`. A yes to online access needs a new click:
/// the user may say no elsewhere in the meantime.
pub(crate) fn to_try_again(mut batch: Vec<Change>) -> Option<Vec<Change>> {
    let mut asked = Settings::default();
    batch.iter().for_each(|change| change.apply(&mut asked));
    if asked.general.online == Online::On {
        batch.retain(|change| !matches!(change, Change::Online(_)));
    }
    (!batch.is_empty()).then_some(batch)
}

/// The last click of each switch keeps its original time through batching.
pub(crate) fn audio_changes<'a>(changes: impl Iterator<Item = &'a Change>) -> AudioChanges {
    let mut audio = AudioChanges::default();
    for change in changes {
        match change {
            Change::Microphone(v) => audio.microphone = Some(*v),
            Change::SystemSound(v) => audio.system_sound = Some(*v),
            Change::Other(_) | Change::Online(_) => {}
        }
    }
    audio
}

/// The exact bytes parsed. Restoring a file can preserve both its length and time.
type FileStamp = Arc<str>;

/// The settings file found and read off the UI thread ([`SettingsStore::read_ahead`]).
pub struct SettingsRead {
    path: Option<PathBuf>,
    /// `None` when the file could not be read or parsed.
    settings: Option<Settings>,
    stamp: Option<FileStamp>,
}

/// The settings file and the settings as last read or written.
pub struct SettingsStore {
    path: Option<PathBuf>,
    /// What the window shows: the file as last read or written, with the changes still on
    /// their way to it.
    current: Settings,
    /// The file as last read or written.
    saved: Settings,
    /// Text of the file as last read. `None` when that failed, and after a write:
    /// Core may have written since, which the next [`SettingsStore::reload`] must see.
    stamp: Option<FileStamp>,
    core: Arc<dyn Tell>,
}

impl SettingsStore {
    /// The user's settings file ([`settings_path`]), told to this session's Core.
    pub fn load() -> SettingsStore {
        Self::load_with(Box::new(CoreClient::new()))
    }

    /// The user's settings file ([`settings_path`]), told to an existing `core` client.
    pub(crate) fn load_with(core: Box<dyn Tell>) -> SettingsStore {
        Self::open(settings_path(), core)
    }

    /// The settings file at `path`, with `core` told of each change. A missing file reads as
    /// the defaults, as does one that cannot be read or parsed (it is then never written:
    /// [`SettingsStore::update`] fails).
    pub fn open(path: Option<PathBuf>, core: Box<dyn Tell>) -> SettingsStore {
        let (current, stamp) = read_with_stamp(path.as_deref());
        Self::with(path, current, stamp, core)
    }

    /// Finds and reads the user's settings file, on any thread; [`SettingsStore::from_read`]
    /// makes the store of it on the UI thread.
    pub fn read_ahead() -> SettingsRead {
        let path = settings_path();
        let (settings, stamp) = read_with_stamp(path.as_deref());
        SettingsRead {
            path,
            settings,
            stamp,
        }
    }

    /// The store of a file read ahead, told to this session's Core: as [`SettingsStore::load`]
    /// at the time of the read.
    pub fn from_read(ahead: SettingsRead) -> SettingsStore {
        Self::from_read_with(ahead, Box::new(CoreClient::new()))
    }

    /// The store of a file read ahead, told to an existing `core` client.
    pub(crate) fn from_read_with(ahead: SettingsRead, core: Box<dyn Tell>) -> SettingsStore {
        Self::with(ahead.path, ahead.settings, ahead.stamp, core)
    }

    fn with(
        path: Option<PathBuf>,
        settings: Option<Settings>,
        stamp: Option<FileStamp>,
        core: Box<dyn Tell>,
    ) -> SettingsStore {
        let current = settings.unwrap_or_default();
        SettingsStore {
            path,
            saved: current.clone(),
            current,
            stamp,
            core: Arc::from(core),
        }
    }

    /// Clones the in-memory settings snapshot and Core notifier without reading the settings
    /// file from disk again (used when creating the sibling view in
    /// [`crate::main_window::MainWindow`]).
    pub(crate) fn clone_snapshot(&self) -> SettingsStore {
        SettingsStore {
            path: self.path.clone(),
            current: self.current.clone(),
            saved: self.saved.clone(),
            stamp: self.stamp.clone(),
            core: Arc::clone(&self.core),
        }
    }

    /// The settings file, if its folder is known.
    pub fn path(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    /// The file's settings as last read or written, without the changes on their way.
    pub fn saved(&self) -> &Settings {
        &self.saved
    }

    /// Shows `change` at once, before it is written.
    pub fn show(&mut self, change: &Change) {
        change.apply(&mut self.current);
    }

    /// A write ended: `written` holds the file's settings after it, `None` when it failed
    /// (the file is read again; one that can't be read keeps the last good settings). The
    /// changes still `pending` are shown again on top.
    pub fn settle(&mut self, written: Option<Settings>, pending: &[Change]) {
        if let Some(written) = written {
            self.saved = written;
            self.stamp = None;
        } else {
            let (fresh, stamp) = read_with_fallback(self.path.as_deref(), Some(&self.saved));
            if let Some(fresh) = fresh {
                self.saved = fresh;
                self.stamp = stamp;
            }
        }
        self.current = self.saved.clone();
        for change in pending {
            change.apply(&mut self.current);
        }
    }

    /// Tells Core the settings file changed.
    pub fn tell_changed(&self) {
        self.core.tell(Request::SettingsChanged);
    }

    /// The settings as last read or written.
    pub fn get(&self) -> &Settings {
        &self.current
    }

    /// Reads the file again, for changes made elsewhere (Core writes the last mode used, the
    /// last tool and the Text extractor's switches). True when the settings changed; a file
    /// that cannot be read or parsed keeps the last good settings. Only an exact
    /// match skips parsing, just as in Core's file watcher.
    pub fn reload(&mut self) -> bool {
        let Some(text) = self.path.as_deref().and_then(file_text) else {
            return false;
        };
        if self.stamp.as_deref() == Some(&text) {
            return false;
        }
        let Ok(reading) = snip_settings::read(&text) else {
            return false;
        };
        let fresh = settings_from(reading, Some(&self.saved));
        self.stamp = Some(text.into());
        self.saved = fresh.clone();
        if fresh == self.current {
            return false;
        }
        self.current = fresh;
        true
    }

    /// Changes the settings with `f` and writes the keys whose values changed, only those
    /// lines, through the shared writer: the file is read again first, so a key
    /// Core wrote meanwhile stays as Core wrote it, and comments and unknown keys stay too.
    /// Then Core is told (`SettingsChanged`). A change that changes nothing writes nothing.
    pub fn update(&mut self, f: impl FnOnce(&mut Settings)) -> Result<(), WriteError> {
        let Some(path) = &self.path else {
            return Err(unknown_folder());
        };
        let (written, wrote) = change_file(path, self.current.clone(), AudioChanges::default(), f)?;
        self.saved = written.clone();
        self.current = written;
        self.stamp = None;
        if wrote {
            self.core.tell(Request::SettingsChanged);
        }
        Ok(())
    }

    /// Writes `edits` as they are, values unchanged ones included, in one write through the
    /// shared writer, if the file then reads back with `ok`; then tells Core. For the
    /// first-run page's "Done", whose choices are written whatever the file held.
    pub fn write(
        &mut self,
        edits: &[Edit],
        ok: impl Fn(&Settings) -> bool,
    ) -> Result<(), WriteError> {
        let Some(path) = &self.path else {
            return Err(unknown_folder());
        };
        self.current = write_values(path, edits, ok)?;
        self.saved = self.current.clone();
        self.stamp = None;
        self.core.tell(Request::SettingsChanged);
        Ok(())
    }
}

/// Reads the file at `path`, makes `f`'s change and writes the keys whose values changed,
/// only those lines, through the shared writer. Returns the settings after,
/// and whether anything was written. A file that cannot be read or parsed: the change is
/// made on `fallback`, and the writer, which reads the file itself, refuses to write it.
/// Blocks (a read, a write, a rename and its retries): off the UI thread.
fn change_file(
    path: &Path,
    fallback: Settings,
    audio: AudioChanges,
    f: impl FnOnce(&mut Settings),
) -> Result<(Settings, bool), WriteError> {
    let old = read_with_fallback(Some(path), Some(&fallback))
        .0
        .unwrap_or(fallback);
    let mut new = old.clone();
    f(&mut new);
    let mut edits = edits_between(&old, &new);
    // With no audio-aware Core, write explicit clicks even if a wrong
    // value parsed as the default. The other keys still use the normal diff.
    for (key, click) in [
        ("microphone", audio.microphone),
        ("system_sound", audio.system_sound),
    ] {
        if let Some(click) = click {
            edits.push(Edit::Set {
                section: "recording",
                key,
                value: click.value.to_string(),
            });
        }
    }
    if edits.is_empty() {
        return Ok((old, false));
    }
    Ok((write_values(path, &edits, |_| true)?, true))
}

/// Makes one ordinary change to the file at `path` ([`change_file`]): for the windows that are
/// not Settings. Blocks: off the UI thread.
pub(crate) fn write_change(
    path: &Path,
    fallback: Settings,
    f: impl FnOnce(&mut Settings),
) -> Result<(Settings, bool), WriteError> {
    change_file(path, fallback, AudioChanges::default(), f)
}

/// Core owns both audio keys. Only a missing Core or a legacy peer that
/// rejects the request permits a file write here. A timeout is ambiguous.
pub(crate) fn write_changes(
    path: &Path,
    changes: &[Change],
    fallback: Settings,
    core: &dyn CoreLink,
) -> Result<(Settings, Option<SettingsStatus>), WriteError> {
    let clicks = audio_changes(changes.iter());
    let mut audio = AudioChanges::default();
    let answer = if clicks == AudioChanges::default() {
        Ok(None)
    } else {
        match core.send(Request::SettingsStatus(clicks)) {
            Ok(reply @ Reply::Status { .. }) => Ok(Some(SettingsStatus::live(reply))),
            Err(IpcError::NoServer) => {
                audio = clicks;
                Ok(None)
            }
            // Old peers close an unknown request. Check a read-only request too:
            // a single dropped reply might be from a Core that applied the click.
            legacy @ (Err(IpcError::Truncated) | Ok(Reply::Ok))
                if core.send(Request::SettingsStatus(AudioChanges::default())) == legacy
                    && core.status().is_some() =>
            {
                audio = clicks;
                Ok(None)
            }
            _ => Err(WriteError::Io(std::io::Error::other(
                "Core did not confirm the audio settings",
            ))),
        }
    };
    let (settings, wrote) = change_file(path, fallback, audio, |s| {
        for change in changes {
            if let Change::Other(_) | Change::Online(_) = change {
                change.apply(s);
            }
        }
    })?;
    let answer = match answer? {
        Some(status) if !wrote => Some(status),
        _ => core.settings_status(wrote),
    };
    Ok((settings, answer))
}

/// The error of a write while the settings folder is unknown.
pub(crate) fn unknown_folder() -> WriteError {
    WriteError::Io(std::io::Error::new(
        ErrorKind::NotFound,
        "the settings folder is unknown (APPDATA is not set)",
    ))
}

fn file_text(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    }
}

fn settings_from(reading: snip_settings::Reading, current: Option<&Settings>) -> Settings {
    if !reading.wrong.is_empty()
        && let Some(current) = current
    {
        reading.keeping(current)
    } else {
        reading.settings
    }
}

fn read_with_stamp(path: Option<&Path>) -> (Option<Settings>, Option<FileStamp>) {
    read_with_fallback(path, None)
}

fn read_with_fallback(
    path: Option<&Path>,
    current: Option<&Settings>,
) -> (Option<Settings>, Option<FileStamp>) {
    if let Some(text) = path.and_then(file_text)
        && let Ok(reading) = snip_settings::read(&text)
    {
        return (Some(settings_from(reading, current)), Some(text.into()));
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_starting_core_is_polled_quickly_only_for_the_first_200_ms() {
        for (ms, expected) in [
            (0, 20),
            (100, 20),
            (180, 20),
            (199, 1),
            (200, 100),
            (4_999, 100),
        ] {
            let interval = core_start_poll(Duration::from_millis(ms));
            assert_eq!(interval.as_millis(), expected);
        }
    }

    /// A Core that only counts what it was told.
    #[derive(Clone, Default)]
    struct FakeCore(Arc<Mutex<Vec<Request>>>, Option<IpcError>);

    impl Tell for FakeCore {
        fn tell(&self, request: Request) {
            self.0.lock().unwrap().push(request);
        }
    }

    /// A fresh folder of this test's own beside the test program, under cargo's target
    /// folder (never C:'s temp, never the real settings folder).
    fn scratch(tag: &str) -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().join(format!("snip-ui-client-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const FILE: &str = "# my settings\n\
                        [screenshots]\n\
                        auto_save = false # kept off\n\
                        future_key = \"from a newer Facet\"\n\
                        \n\
                        [general]\n\
                        tray_icon = false\n";

    #[test]
    fn update_writes_only_the_changed_keys_and_tells_core_once() {
        let dir = scratch("update");
        let path = dir.join("settings.toml");
        std::fs::write(&path, FILE).unwrap();
        let core = FakeCore::default();
        let mut store = SettingsStore::open(Some(path.clone()), Box::new(core.clone()));
        assert!(!store.get().general.tray_icon);

        store
            .update(|s| {
                s.general.tray_icon = true;
                s.screenshots.sound = !s.screenshots.sound;
            })
            .unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        // The comments, the untouched key and the unknown key stay, byte for byte.
        assert!(text.starts_with("# my settings\n[screenshots]\nauto_save = false # kept off\n"));
        assert!(text.contains("future_key = \"from a newer Facet\"\n"));
        assert!(text.contains("tray_icon = true\n"));
        assert!(!text.contains("tray_icon = false"));
        // Only the two keys changed: the file grew by the one new line, `sound`.
        assert_eq!(text.lines().count(), FILE.lines().count() + 1);
        let read_back = snip_settings::parse(&text).unwrap();
        assert_eq!(&read_back, store.get());
        assert!(read_back.general.tray_icon);
        assert_eq!(*core.0.lock().unwrap(), vec![Request::SettingsChanged]);

        // Nothing changed: nothing written, Core not told again.
        store.update(|s| s.general.tray_icon = true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(core.0.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    impl CoreLink for FakeCore {
        fn send(&self, request: Request) -> Result<Reply, IpcError> {
            let click = matches!(request, Request::SettingsStatus(_));
            self.tell(request);
            if click && let Some(error) = self.1 {
                return Err(error);
            }
            Ok(Reply::Status {
                audio: Some(snip_ipc::RecordingAudio {
                    microphone: false,
                    system_sound: true,
                }),
                paused: false,
                recording: false,
                hook_alive: true,
                version: "test".into(),
                always: snip_ipc::Always::Off,
                failed_shortcuts: vec![],
                first_run_done: true,
            })
        }
        fn start_if_needed(&self) -> bool {
            false
        }
    }

    #[test]
    fn a_failed_yes_to_online_access_is_not_tried_again() {
        let kept = |answers: &[bool]| {
            let mut batch = vec![Change::Other(Arc::new(|s| s.general.tray_icon = true))];
            batch.extend(answers.iter().copied().map(Change::Online));
            to_try_again(batch).map(|b| b.len())
        };
        assert_eq!(kept(&[true]), Some(1));
        assert_eq!(kept(&[false, true]), Some(1));
        assert_eq!(kept(&[true, false]), Some(3));
        assert!(to_try_again(vec![Change::Online(true)]).is_none());
    }

    #[test]
    fn queued_audio_batch_leaves_a_newer_overlay_choice_on_disk() {
        let dir = scratch("queued-audio");
        let path = dir.join("settings.toml");
        let mut fallback = Settings::default();
        fallback.recording.microphone = true;
        let core = FakeCore::default();
        let mut again = Change::Microphone(AudioChoice { value: true, at: 1 });
        again.asked_again();
        assert!(
            audio_changes([&again].into_iter())
                .microphone
                .is_some_and(|c| c.value && c.at > 1)
        );
        let first = Change::Microphone(AudioChoice::now(false));
        let second = Change::SystemSound(AudioChoice::now(true));
        let mic = AudioChoice::now(true);
        let sound = AudioChoice::now(false);
        let batch = [
            first,
            second,
            Change::Microphone(mic),
            Change::SystemSound(sound),
            Change::Other(Arc::new(|s| s.general.tray_icon = true)),
        ];
        std::fs::write(
            &path,
            "[general]\ntray_icon = false\n[recording]\nmicrophone = false\nsystem_sound = true\n",
        )
        .unwrap();
        let (written, status) = write_changes(&path, &batch, fallback, &core).unwrap();
        assert!(status.is_some() && written.general.tray_icon);
        assert!(!written.recording.microphone && written.recording.system_sound);
        let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            saved.general.tray_icon && !saved.recording.microphone && saved.recording.system_sound
        );
        assert_eq!(
            core.0.lock().unwrap()[0],
            Request::SettingsStatus(AudioChanges {
                microphone: Some(mic),
                system_sound: Some(sound)
            })
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_missing_or_legacy_core_allows_a_local_audio_write() {
        let dir = scratch("audio-peers");
        let path = dir.join("settings.toml");
        let batch = [Change::Microphone(AudioChoice::now(true))];
        for error in [IpcError::Timeout, IpcError::NoServer, IpcError::Truncated] {
            std::fs::write(&path, "[recording]\nmicrophone = false\n").unwrap();
            let core = FakeCore(Default::default(), Some(error));
            let result = write_changes(&path, &batch, Settings::default(), &core);
            let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(saved.recording.microphone, error != IpcError::Timeout);
            assert_eq!(result.is_ok(), saved.recording.microphone);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn microphone_reload_keeps_a_wrong_key_and_reads_other_keys() {
        let dir = scratch("audio-wrong");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[recording]\nmicrophone = true\n").unwrap();
        let mut store = SettingsStore::open(Some(path.clone()), Box::new(FakeCore::default()));
        std::fs::write(
            &path,
            "[recording]\nmicrophone = 'off'\nsystem_sound = false\n",
        )
        .unwrap();
        store.reload();
        assert!(store.get().recording.microphone);
        assert!(!store.get().recording.system_sound);
        let (written, _) = write_changes(
            &path,
            &[Change::Microphone(AudioChoice::now(false))],
            store.saved().clone(),
            &CoreClient { pipe: None },
        )
        .unwrap();
        assert!(!written.recording.microphone);
        assert!(
            snip_settings::read(&std::fs::read_to_string(&path).unwrap())
                .unwrap()
                .wrong
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn microphone_reload_reads_changes_with_the_same_length_and_time() {
        let dir = scratch("audio-time");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[recording]\nmicrophone = false\n").unwrap();
        let mut store = SettingsStore::open(Some(path.clone()), Box::new(FakeCore::default()));
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, "[recording]\nmicrophone = true \n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        assert!(store.reload());
        assert!(store.get().recording.microphone);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reload_skips_unchanged_file_and_detects_external_changes() {
        let dir = scratch("reload-stamp");
        let path = dir.join("settings.toml");
        let mut store = SettingsStore::open(Some(path.clone()), Box::new(FakeCore::default()));
        // A missing file still means the defaults.
        assert!(!store.reload());
        assert!(!store.get().general.tray_icon);

        // Creating the file with different values reloads.
        std::fs::write(&path, "[general]\ntray_icon = true\n").unwrap();
        assert!(store.reload());
        assert!(store.get().general.tray_icon);
        // Immediate re-check with unchanged bytes short-circuits cleanly.
        assert!(!store.reload());

        // External edit with different size reloads immediately.
        std::fs::write(
            &path,
            "[general]\ntray_icon = false\n[screenshots]\nsound = true\n",
        )
        .unwrap();
        assert!(store.reload());
        assert!(!store.get().general.tray_icon);
        assert!(store.get().screenshots.sound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clone_snapshot_reuses_loaded_settings_and_stamp_without_reading_disk() {
        let dir = scratch("clone-snapshot");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[general]\ntray_icon = true\n").unwrap();
        let core = FakeCore::default();
        let store = SettingsStore::open(Some(path.clone()), Box::new(core.clone()));
        assert!(store.get().general.tray_icon);

        let mut cloned = store.clone_snapshot();
        assert_eq!(cloned.get(), store.get());
        assert_eq!(cloned.saved(), store.saved());
        assert_eq!(cloned.path(), store.path());
        // The cloned store keeps the parsed text so an immediate reload skips parsing.
        assert!(!cloned.reload());
        cloned.tell_changed();
        assert_eq!(*core.0.lock().unwrap(), vec![Request::SettingsChanged]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_sees_what_core_wrote_right_after_a_write_of_ours() {
        let dir = scratch("reload-after-write");
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[recording]\nfps = 60\n").unwrap();
        let mut store = SettingsStore::open(Some(path.clone()), Box::new(FakeCore::default()));
        // Our write ended with the tray icon off; Core wrote the sound before we heard of it.
        let mut written = store.saved.clone();
        written.general.tray_icon = false;
        std::fs::write(
            &path,
            "[general]\ntray_icon = false\n[recording]\nfps = 60\n[screenshots]\nsound = false\n",
        )
        .unwrap();
        assert!(store.get().screenshots.sound);
        store.settle(Some(written), &[]);
        assert!(store.reload());
        assert!(!store.get().screenshots.sound);
        assert!(store.stamp.is_some());
        assert!(!store.reload());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
